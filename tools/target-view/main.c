#ifndef __linux__
#error Target-view backend requires Linux FUSE3 and openat2 UAPI
#endif
/* Disposable Linux fixture for a session-owned target root, not a shipping
 * filesystem. Only a host-held socketpair commits the complete reserved
 * generation. The workload receives no socket/backing fds. Ordinary backing
 * paths cannot follow symlink parents. */
#define _GNU_SOURCE
#define FUSE_USE_VERSION 35
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <fuse.h>
#include <linux/openat2.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <unistd.h>
#define NMAX 8
struct slot {
  char p[512];
  int fd;
  mode_t mode;
  off_t size;
} slots[NMAX];
int count, back, ctl, logfd;
static atomic_int state;
static int selected(const char *p) {
  for (int i = 0; i < count; i++)
    if (!strcmp(p, slots[i].p))
      return atomic_load(&state) == 2 ? -1 : i;
  return -1;
}
static int ancestor(const char *p) {
  size_t n = strlen(p);
  for (int i = 0; i < count; i++)
    if (!strncmp(p, slots[i].p, n) && slots[i].p[n] == '/')
      return 1;
  return 0;
}
static int safeopen(const char *p, int flags, mode_t mode) {
  struct open_how h = {.flags = (unsigned)(flags | O_CLOEXEC),
                       .mode = mode & 07777,
                       .resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
                                  RESOLVE_NO_MAGICLINKS};
  return syscall(SYS_openat2, back, p[1] ? p + 1 : ".", &h, sizeof(h));
}
static int dirfor(const char *p, char *n) {
  const char *q = strrchr(p, '/');
  size_t m = q ? (size_t)(q - p) : 0;
  if (!q || !q[1] || strlen(q + 1) > 255 || m >= 4095 || !strcmp(q + 1, ".") ||
      !strcmp(q + 1, "..")) {
    errno = EINVAL;
    return -1;
  }
  strcpy(n, q + 1);
  char d[4096];
  if (!m)
    strcpy(d, "/");
  else {
    memcpy(d, p, m);
    d[m] = 0;
  }
  return safeopen(d, O_RDONLY | O_DIRECTORY, 0);
}
static char nonce[33], occurrence[65];
static void *control(void *x) {
  (void)x;
  unsigned char frame[1 + 32 + 64 + 64];
  char ancillary[CMSG_SPACE(sizeof(int) * NMAX)];
  for (;;) {
    struct iovec io = {.iov_base = frame, .iov_len = sizeof frame};
    struct msghdr m = {.msg_iov = &io,
                       .msg_iovlen = 1,
                       .msg_control = ancillary,
                       .msg_controllen = sizeof ancillary};
    int fs[NMAX], nf = 0;
    ssize_t n = recvmsg(ctl, &m, MSG_CMSG_CLOEXEC);
    if (n != (ssize_t)sizeof frame || m.msg_flags & (MSG_CTRUNC | MSG_TRUNC) ||
        memcmp(frame + 1, nonce, 32) || memcmp(frame + 33, occurrence, 64) ||
        atomic_load(&state) != 0)
      break;
    for (struct cmsghdr *h = CMSG_FIRSTHDR(&m); h; h = CMSG_NXTHDR(&m, h)) {
      if (h->cmsg_level != SOL_SOCKET || h->cmsg_type != SCM_RIGHTS ||
          h->cmsg_len < CMSG_LEN(0))
        goto bad;
      size_t z = (h->cmsg_len - CMSG_LEN(0)) / sizeof(int);
      if (z > (size_t)(NMAX - nf))
        goto bad;
      memcpy(fs + nf, CMSG_DATA(h), z * sizeof(int));
      nf += (int)z;
    }
    if (frame[0] == 'L' && nf == 0)
      atomic_store(&state, 2);
    else if (frame[0] == 'C' && nf == count) {
      unsigned long long total = 0;
      for (int i = 0; i < nf; i++) {
        struct stat s;
        int bits = fcntl(fs[i], F_GET_SEALS);
        if (bits < 0 || (bits & 15) != 15 || fstat(fs[i], &s) < 0 ||
            !S_ISREG(s.st_mode) || s.st_size < 0 || s.st_size > 536870912)
          goto bad;
        total += (unsigned long long)s.st_size;
        if (total > 2147483648ULL)
          goto bad;
        slots[i].fd = fs[i];
        slots[i].size = s.st_size;
      }
      atomic_store(&state, 1);
    } else
      goto bad;
    frame[0] = 'A';
    if (send(ctl, frame, sizeof frame, MSG_NOSIGNAL) != (ssize_t)sizeof frame)
      break;
    continue;
  bad:
    break;
  }
  atomic_store(&state, -1);
  shutdown(ctl, SHUT_RDWR);
  return NULL;
}

static void *init(struct fuse_conn_info *c, struct fuse_config *cfg) {
  (void)c;
  cfg->entry_timeout = 0;
  cfg->negative_timeout = 0;
  cfg->attr_timeout = 0;
  cfg->kernel_cache = 0;
  cfg->use_ino = 0;
  pthread_t t;
  if (pthread_create(&t, NULL, control, NULL))
    abort();
  pthread_detach(t);
  return NULL;
}
static int get(const char *p, struct stat *s, struct fuse_file_info *f) {
  (void)f;
  int i = selected(p);
  if (i >= 0) {
    int k = atomic_load(&state);
    if (k != 1)
      return k < 0 ? -EIO : -ENOENT;
    if (fstat(slots[i].fd, s) < 0)
      return -errno;
    s->st_mode = S_IFREG | slots[i].mode;
    s->st_nlink = 1;
    return 0;
  }
  int h = safeopen(p, O_PATH, 0);
  if (h < 0)
    return -errno;
  int z = fstat(h, s) < 0 ? -errno : 0;
  close(h);
  return z;
}
static int ls(const char *p, void *b, fuse_fill_dir_t fill, off_t o,
              struct fuse_file_info *f, enum fuse_readdir_flags flags) {
  (void)o;
  (void)f;
  (void)flags;
  int fd = safeopen(p, O_RDONLY | O_DIRECTORY, 0);
  if (fd < 0)
    return -errno;
  DIR *d = fdopendir(fd);
  if (!d) {
    int z = -errno;
    close(fd);
    return z;
  }
  struct dirent *en;
  while ((en = readdir(d))) {
    char full[4096];
    if (snprintf(full, sizeof full, "%s%s%s", p, p[1] ? "/" : "", en->d_name) >=
        (int)sizeof full)
      continue;
    if (selected(full) < 0)
      fill(b, en->d_name, NULL, 0, 0);
  }
  closedir(d);
  int k = atomic_load(&state);
  if (k == 1 && !strcmp(p, "/debug/deps"))
    for (int i = 0; i < count; i++)
      fill(b, strrchr(slots[i].p, '/') + 1, NULL, 0, 0);
  return 0;
}
static long groupof(int pid) {
  char path[64], line[128];
  snprintf(path, sizeof path, "/proc/%d/status", pid);
  FILE *f = fopen(path, "r");
  long g = -1;
  if (f) {
    while (fgets(line, sizeof line, f))
      if (sscanf(line, "Tgid: %ld", &g) == 1)
        break;
    fclose(f);
  }
  return g;
}
static int op(const char *p, struct fuse_file_info *f) {
  int i = selected(p), fd;
  if (i >= 0) {
    if ((f->flags & O_ACCMODE) != O_RDONLY || (f->flags & (O_TRUNC | O_CREAT)))
      return -EROFS;
    int k = atomic_load(&state);
    if (k != 1)
      return k < 0 ? -EIO : -ENOENT;
    fd = fcntl(slots[i].fd, F_DUPFD_CLOEXEC, 3);
    dprintf(logfd, "OPEN %d %ld %s\n", fuse_get_context()->pid,
            groupof(fuse_get_context()->pid), p);
  } else
    fd = safeopen(
        p, f->flags & ~0x20,
        0); /* FMODE_EXEC is a FUSE kernel intent, not an openat2 flag. */
  if (fd < 0) {
    int z = errno;
    dprintf(logfd, "OPENERR %s flags=%x errno=%d\n", p, f->flags, z);
    return -z;
  }
  f->fh = fd;
  return 0;
}
static int create(const char *p, mode_t m, struct fuse_file_info *f) {
  if (selected(p) >= 0 || ancestor(p))
    return -EROFS;
  int fd = safeopen(p, f->flags | O_CREAT, m);
  if (fd < 0)
    return -errno;
  f->fh = fd;
  return 0;
}
static int readf(const char *p, char *b, size_t n, off_t off,
                 struct fuse_file_info *f) {
  if (selected(p) >= 0 && atomic_load(&state) != 1)
    return -EIO;
  ssize_t z = pread(f->fh, b, n, off);
  return z < 0 ? -errno : (int)z;
}
static int writef(const char *p, const char *b, size_t n, off_t off,
                  struct fuse_file_info *f) {
  if (selected(p) >= 0)
    return -EROFS;
  ssize_t z = pwrite(f->fh, b, n, off);
  return z < 0 ? -errno : (int)z;
}
static int release(const char *p, struct fuse_file_info *f) {
  (void)p;
  return close(f->fh) < 0 ? -errno : 0;
}
static int syncf(const char *p, int data, struct fuse_file_info *f) {
  (void)p;
  return (data ? fdatasync(f->fh) : fsync(f->fh)) < 0 ? -errno : 0;
}
static int rm1(const char *p, int flag) {
  if (selected(p) >= 0 || ancestor(p))
    return -EROFS;
  char n[256];
  int fd = dirfor(p, n);
  if (fd < 0)
    return -errno;
  int z = unlinkat(fd, n, flag) < 0 ? -errno : 0;
  close(fd);
  return z;
}
static int rmf(const char *p) { return rm1(p, 0); }
static int rmd(const char *p) { return rm1(p, AT_REMOVEDIR); }
static int mk(const char *p, mode_t m) {
  if (selected(p) >= 0)
    return -EROFS;
  char n[256];
  int fd = dirfor(p, n);
  if (fd < 0)
    return -errno;
  int z = mkdirat(fd, n, m) < 0 ? -errno : 0;
  close(fd);
  return z;
}
static int pair(const char *a, const char *b, unsigned flags, int link) {
  if (selected(a) >= 0 || selected(b) >= 0 || ancestor(a) || ancestor(b))
    return -EROFS;
  char n[256], m[256];
  int x = dirfor(a, n);
  if (x < 0)
    return -errno;
  int y = dirfor(b, m);
  if (y < 0) {
    int z = -errno;
    close(x);
    return z;
  }
  int q =
      link ? linkat(x, n, y, m, 0) : syscall(SYS_renameat2, x, n, y, m, flags);
  int z = q < 0 ? -errno : 0;
  close(x);
  close(y);
  return z;
}
static int renamef(const char *a, const char *b, unsigned f) {
  return pair(a, b, f, 0);
}
static int linkf(const char *a, const char *b) { return pair(a, b, 0, 1); }
static int mod1(const char *p, struct fuse_file_info *f, int op, mode_t m,
                off_t size, const struct timespec tv[2]) {
  if (selected(p) >= 0 || ancestor(p))
    return -EROFS;
  int fd = f ? (int)f->fh : safeopen(p, op == 1 ? O_WRONLY : O_RDONLY, 0);
  if (fd < 0)
    return -errno;
  int q = op == 1   ? ftruncate(fd, size)
          : op == 2 ? fchmod(fd, m)
                    : futimens(fd, tv);
  int z = q < 0 ? -errno : 0;
  if (!f)
    close(fd);
  return z;
}
static int truncate_file(const char *p, off_t n, struct fuse_file_info *f) {
  return mod1(p, f, 1, 0, n, NULL);
}
static int chmodf(const char *p, mode_t m, struct fuse_file_info *f) {
  return mod1(p, f, 2, m, 0, NULL);
}
static int timef(const char *p, const struct timespec tv[2],
                 struct fuse_file_info *f) {
  return mod1(p, f, 3, 0, 0, tv);
}
static int statfsf(const char *p, struct statvfs *s) {
  (void)p;
  return fstatvfs(back, s) < 0 ? -errno : 0;
}
int main(int argc, char **argv) {
  if (argc < 7 || (argc - 7) % 2)
    return 2;
  back = open(argv[1], O_RDONLY | O_DIRECTORY | O_CLOEXEC);
  ctl = atoi(argv[2]);
  logfd = atoi(argv[3]);
  if (strlen(argv[5]) != 32 || strlen(argv[6]) != 64)
    return 3;
  memcpy(nonce, argv[5], 32);
  memcpy(occurrence, argv[6], 64);
  count = (argc - 7) / 2;
  if (back < 0 || count < 1 || count > NMAX)
    return 3;
  for (int i = 0; i < count; i++) {
    char *n = argv[7 + i * 2];
    if (!*n || strlen(n) > 255 || strchr(n, '/') || !strcmp(n, ".") ||
        !strcmp(n, ".."))
      return 4;
    snprintf(slots[i].p, sizeof slots[i].p, "/debug/deps/%s", n);
    slots[i].fd = -1;
    slots[i].mode = strtoul(argv[8 + i * 2], NULL, 8);
    if (slots[i].mode != 0600 && slots[i].mode != 0644 &&
        slots[i].mode != 0700 && slots[i].mode != 0755)
      return 5;
    for (int j = 0; j < i; j++)
      if (!strcmp(slots[i].p, slots[j].p))
        return 6;
  }

  if (prctl(PR_SET_DUMPABLE, 0, 0, 0, 0)) {
    return 7;
  }
  struct fuse_operations ops = {.init = init,
                                .getattr = get,
                                .readdir = ls,
                                .open = op,
                                .create = create,
                                .read = readf,
                                .write = writef,
                                .release = release,
                                .fsync = syncf,
                                .unlink = rmf,
                                .rmdir = rmd,
                                .mkdir = mk,
                                .rename = renamef,
                                .link = linkf,
                                .truncate = truncate_file,
                                .chmod = chmodf,
                                .utimens = timef,
                                .statfs = statfsf};
  char *args[] = {argv[0], "-f", "-s", "-o", "default_permissions",
                  argv[4], NULL};
  return fuse_main(6, args, &ops, NULL);
}
