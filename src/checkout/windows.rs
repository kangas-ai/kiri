//! Narrow Windows host contract: fixed local NTFS, ordinary DOS names and a
//! dedicated cache provisioned with a private inheritable ACL from the outset.
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    env,
    ffi::c_void,
    fs, io, mem,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use tokio::process::Command;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub(super) const HOST: &str = "x86_64-pc-windows-msvc";
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn open_metadata(p: &Path, access: u32) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(p)
}
fn info(p: &Path) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let file = open_metadata(p, FILE_READ_ATTRIBUTES)?;
    handle_info(&file)
}
fn handle_info(file: &fs::File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    unsafe {
        let mut i = mem::zeroed();
        check(GetFileInformationByHandle(file.as_raw_handle(), &mut i))?;
        ensure!(
            i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "reparse point unsupported"
        );
        Ok(i)
    }
}
fn id(i: &BY_HANDLE_FILE_INFORMATION) -> (u64, u64) {
    (
        i.dwVolumeSerialNumber.into(),
        ((i.nFileIndexHigh as u64) << 32) | i.nFileIndexLow as u64,
    )
}
pub(super) fn workspace_id(p: &Path) -> Result<(u64, u64)> {
    Ok(id(&info(p)?))
}
pub(super) fn regular(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_file()) && info(p).is_ok_and(|i| i.nNumberOfLinks == 1)
}
pub(super) fn directory(p: &Path) -> bool {
    p.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}
pub(super) fn executable(p: &Path) -> bool {
    p.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")) && regular(p)
}

pub(super) fn normal_path(p: &Path) -> Result<PathBuf> {
    let text = p.to_str().context("unsupported non-Unicode path")?;
    let s = text.strip_prefix(r"\\?\").unwrap_or(text);
    ensure!(
        s.is_ascii()
            && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && s.as_bytes().get(1..3) == Some(b":\\"),
        "expected absolute local DOS path"
    );
    if !s[3..].is_empty() {
        for c in s[3..].split('\\') {
            let stem = c.split('.').next().unwrap().trim_end().to_ascii_uppercase();
            ensure!(
                !c.is_empty()
                    && !c.ends_with([' ', '.'])
                    && !c.bytes().any(|b| b < 32 || b"<>:\"/|?*".contains(&b))
                    && !matches!(
                        stem.as_str(),
                        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
                    )
                    && !(stem.len() == 4
                        && (stem.starts_with("COM") || stem.starts_with("LPT"))
                        && stem.as_bytes()[3].is_ascii_digit()),
                "unsupported DOS path component"
            );
        }
    }
    let path = PathBuf::from(s);
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        ensure!(
            component.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "reparse point unsupported"
        );
    }
    let canonical = path.canonicalize()?;
    ensure!(
        canonical
            .to_str()
            .and_then(|v| v.strip_prefix(r"\\?\"))
            .is_some_and(|v| v.eq_ignore_ascii_case(s)),
        "aliased path unsupported"
    );
    let drive = wide(&s[..3]);
    let mut name = [0u16; 32];
    unsafe {
        ensure!(
            GetDriveTypeW(drive.as_ptr()) == 3,
            "requires local fixed disk"
        );
        check(GetVolumeInformationW(
            drive.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        ))?;
    }
    ensure!(name.starts_with(&[78, 84, 70, 83, 0]), "requires NTFS");
    Ok(PathBuf::from(
        canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap(),
    ))
}
pub(super) fn separate(a: &Path, b: &Path) -> Result<()> {
    for (a, b) in [(a, b), (b, a)] {
        let wanted = workspace_id(&normal_path(a)?)?;
        for parent in normal_path(b)?.ancestors() {
            ensure!(
                workspace_id(parent)? != wanted,
                "cache must be outside checkout"
            );
        }
    }
    Ok(())
}

struct Allocation(*mut c_void);
impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn token() -> Result<OwnedHandle> {
    unsafe {
        let mut h = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut h))?;
        Ok(OwnedHandle::from_raw_handle(h))
    }
}
pub(super) fn unprivileged() -> Result<()> {
    unsafe {
        let token = token()?;
        let mut elevation: TOKEN_ELEVATION = mem::zeroed();
        let mut size = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        ))?;
        ensure!(
            elevation.TokenIsElevated == 0,
            "local mode requires a non-elevated user"
        );
        Ok(())
    }
}
struct Principals {
    user_info: Vec<usize>,
    installer: Allocation,
}
impl Principals {
    fn current() -> Result<Self> {
        unsafe {
            let token = token()?;
            let mut size = 0;
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
            ensure!(
                size as usize >= mem::size_of::<TOKEN_USER>(),
                "token user unavailable"
            );
            let mut user_info = vec![0usize; (size as usize).div_ceil(mem::size_of::<usize>())];
            check(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user_info.as_mut_ptr().cast(),
                size,
                &mut size,
            ))?;
            let mut sid = null_mut();
            check(ConvertStringSidToSidW(
                wide("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464").as_ptr(),
                &mut sid,
            ))?;
            Ok(Self {
                user_info,
                installer: Allocation(sid),
            })
        }
    }
    fn user(&self) -> PSID {
        unsafe { (*self.user_info.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
    fn trusted(&self, sid: PSID) -> bool {
        unsafe {
            EqualSid(self.user(), sid) != 0
                || EqualSid(self.installer.0, sid) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        }
    }
    fn acl(&self, file: &fs::File, private: bool, is_dir: bool) -> Result<()> {
        unsafe {
            let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
            // Cargo's incremental files can exceed MAX_PATH. Query the open
            // object, not its normalized DOS name through another Win32 API.
            let status = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32).into());
            }
            let _owned = Allocation(descriptor);
            ensure!(
                !owner.is_null() && self.trusted(owner) && !acl.is_null(),
                "untrusted owner or missing DACL"
            );
            let mut inheritance = false;
            for index in 0..(*acl).AceCount {
                let mut raw = null_mut();
                check(GetAce(acl, index.into(), &mut raw))?;
                let header = &*raw.cast::<ACE_HEADER>();
                let flags = u32::from(header.AceFlags);
                if !private && flags & INHERIT_ONLY_ACE != 0 {
                    continue;
                }
                // Refuse unknown ACE forms instead of guessing at conditional rights.
                ensure!(header.AceType <= 1, "unsupported ACL entry");
                if header.AceType == 1 {
                    continue;
                }
                let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
                let sid = (&raw const ace.SidStart).cast_mut().cast();
                if self.trusted(sid) {
                    if EqualSid(self.user(), sid) != 0
                        && flags
                            & (OBJECT_INHERIT_ACE
                                | CONTAINER_INHERIT_ACE
                                | NO_PROPAGATE_INHERIT_ACE)
                            == OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
                        && ace.Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS
                    {
                        inheritance = true;
                    }
                } else {
                    // On an ancestor, list/read and creating unrelated children do
                    // not grant replacement of this already-existing component.
                    let readonly_or_add = FILE_GENERIC_READ
                        | FILE_GENERIC_EXECUTE
                        | FILE_ADD_FILE
                        | FILE_ADD_SUBDIRECTORY;
                    ensure!(
                        !private && ace.Mask & !readonly_or_add == 0,
                        "non-private ACL or replaceable ancestor"
                    );
                }
            }
            ensure!(
                !private || !is_dir || inheritance,
                "requires inheritable private user full control"
            );
            Ok(())
        }
    }
}

pub(super) fn private(p: &Path) -> Result<()> {
    let root = normal_path(p)?;
    ensure!(directory(&root), "expected private cache directory");
    let who = Principals::current()?;
    for parent in root
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        who.acl(&open_metadata(parent, READ_CONTROL)?, false, true)?;
    }
    // Verify pre-existing contents too. Cargo uses hard links internally: every
    // name of a multiply-linked file must be accounted for within this tree.
    let mut links = HashMap::new();
    let mut stack = vec![root];
    while let Some(path) = stack.pop() {
        // Reject Win32-normalized names before opening anything by DOS path.
        let path = normal_path(&path)?;
        let file = open_metadata(&path, FILE_READ_ATTRIBUTES | READ_CONTROL)?;
        let i = handle_info(&file)?;
        let dir = i.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        who.acl(&file, true, dir)?;
        if dir {
            for entry in path.read_dir()? {
                stack.push(entry?.path());
            }
        } else if i.nNumberOfLinks != 1 {
            let e = links.entry(id(&i)).or_insert((0usize, i.nNumberOfLinks));
            e.0 += 1;
        }
    }
    ensure!(
        links.values().all(|&(seen, count)| seen == count as usize),
        "external target hard link"
    );
    Ok(())
}
pub(super) fn create_private(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}
pub(super) fn cargo_home() -> Result<PathBuf> {
    Ok(env::var_os("CARGO_HOME").map(PathBuf::from).unwrap_or(
        PathBuf::from(env::var_os("USERPROFILE").context("missing user profile")?).join(".cargo"),
    ))
}
// Machine-wide Visual Studio Installer discovery uses its ProgramData catalog.
// Resolve machine folders via the shell, never through caller-provided tool paths.
fn machine_folder(id: u32) -> Result<PathBuf> {
    use windows_sys::Win32::UI::Shell::SHGetFolderPathW;
    let mut buf = [0u16; 260]; // SHGetFolderPathW requires a MAX_PATH buffer
    let hr = unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, buf.as_mut_ptr()) };
    ensure!(hr == 0, "machine folder unavailable ({hr:#x})");
    let end = buf
        .iter()
        .position(|&c| c == 0)
        .context("folder path too long")?;
    normal_path(Path::new(&String::from_utf16(&buf[..end])?))
}
pub(super) fn host_tool(name: &str) -> Result<Command> {
    use windows_sys::Win32::UI::Shell::{
        CSIDL_COMMON_APPDATA, CSIDL_PROGRAM_FILES, CSIDL_PROGRAM_FILESX86,
    };
    ensure!(
        matches!(name, "cargo" | "rustc" | "rustdoc"),
        "unsupported host executable"
    );
    let paths = env::var_os("PATH").context("missing PATH")?;
    let bin = normal_path(&env::split_paths(&paths).next().context("empty PATH")?)?;
    for tool in ["cargo.exe", "rustc.exe", "rustdoc.exe"] {
        ensure!(
            executable(&bin.join(tool)),
            "put the direct native toolchain bin first on PATH"
        );
    }
    let exe = bin.join(format!("{name}.exe"));
    let mut cmd = super::base_tool(exe.to_str().context("unsupported tool path")?);
    for key in [
        "SystemRoot",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let data = machine_folder(CSIDL_COMMON_APPDATA)?;
    let programs = machine_folder(CSIDL_PROGRAM_FILES)?;
    cmd.env("ProgramData", &data)
        .env("ALLUSERSPROFILE", data)
        .env("ProgramFiles", &programs)
        .env("ProgramW6432", programs)
        .env("ProgramFiles(x86)", machine_folder(CSIDL_PROGRAM_FILESX86)?);
    // Cargo must not resolve the compiler from the project directory or a
    // package-provided PATH entry. MSVC discovery is native (not a vcvars shell).
    let os = normal_path(&PathBuf::from(
        env::var_os("SystemRoot").context("missing SystemRoot")?,
    ))?;
    cmd.env(
        "PATH",
        env::join_paths([bin.clone(), normal_path(&os.join("System32"))?, os])?,
    );
    cmd.env("RUSTC", bin.join("rustc.exe"))
        .env("RUSTDOC", bin.join("rustdoc.exe"));
    Ok(cmd)
}
