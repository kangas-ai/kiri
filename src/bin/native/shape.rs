//! Positive source and command languages. No inferred closure from dep-info.
use std::{collections::BTreeSet, path::Path};

fn ident(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn integer(s: &str) -> bool {
    matches!(
        s,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
    )
}

/// Functions with integer parameters, a primitive integer result, and a single
/// arithmetic expression. No comments, attributes, macros, modules, externs,
/// file/environment reads, string literals, calls or additional items.
pub(super) fn simple_source(bytes: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return false;
    };
    if s.len() > 64 << 10 || !s.is_ascii() || s.contains("/*") || s.contains("//") {
        return false;
    }
    let mut tokens = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let c = rest.as_bytes()[0];
        if c.is_ascii_whitespace() {
            rest = &rest[1..];
            continue;
        }
        let n = if c.is_ascii_alphanumeric() || c == b'_' {
            rest.bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count()
        } else if rest.starts_with("->") {
            2
        } else {
            1
        };
        tokens.push(&rest[..n]);
        rest = &rest[n..];
    }
    if tokens.is_empty() {
        return false;
    }
    let mut t = tokens.into_iter().peekable();
    while t.peek().is_some() {
        t.next_if_eq(&"pub");
        if t.next() != Some("fn") || !t.next().is_some_and(ident) || t.next() != Some("(") {
            return false;
        }
        let mut params = BTreeSet::new();
        if t.peek() != Some(&")") {
            loop {
                let Some(name) = t.next().filter(|s| ident(s)) else {
                    return false;
                };
                if !params.insert(name) || t.next() != Some(":") || !t.next().is_some_and(integer) {
                    return false;
                }
                if t.next_if_eq(&",").is_none() {
                    break;
                }
            }
        }
        if t.next() != Some(")")
            || t.next() != Some("->")
            || !t.next().is_some_and(integer)
            || t.next() != Some("{")
        {
            return false;
        }
        let (mut depth, mut operand) = (0usize, true);
        loop {
            match t.next() {
                Some("(") if operand => depth += 1,
                Some(")") if !operand && depth > 0 => depth -= 1,
                Some("+" | "-" | "*" | "/" | "%") if !operand => operand = true,
                Some(v)
                    if operand && (params.contains(v) || v.bytes().all(|b| b.is_ascii_digit())) =>
                {
                    operand = false
                }
                Some("}") if !operand && depth == 0 => break,
                _ => return false,
            }
        }
    }
    true
}

/// Admission view only. Cache identity and execution still use the original argv.
pub(super) struct Call<'a> {
    pub source: &'a Path,
    pub name: &'a str,
    pub names: [String; 3],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Decline {
    Layout,
    Unsupported,
    Duplicate,
    Missing,
}
impl std::fmt::Display for Decline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Layout => "unsupported source, output, or dependency layout",
            Self::Unsupported => "unsupported compiler option or operand",
            Self::Duplicate => "duplicate compiler option",
            Self::Missing => "missing compiler option or operand",
        })
    }
}
impl std::error::Error for Decline {}

pub(super) fn call<'a>(
    mut i: impl Iterator<Item = &'a str>,
    out: &str,
) -> Result<Call<'a>, Decline> {
    let mut seen = BTreeSet::new();
    let (mut source, mut name, mut suffix) = (None, None, None);
    while let Some(arg) = i.next() {
        let key = match arg {
            "--crate-name" => {
                let n = i.next().ok_or(Decline::Missing)?;
                if !ident(n) || n.len() > 64 {
                    return Err(Decline::Unsupported);
                }
                name = Some(n);
                arg
            }
            "--crate-type" if i.next().ok_or(Decline::Missing)? == "lib" => arg,
            "--edition=2021" | "--edition=2024" => "edition",
            "--error-format=json" | "--emit=dep-info,metadata,link" => arg,
            "--json=diagnostic-rendered-ansi,artifacts,future-incompat"
            | "--json=diagnostic-rendered-ansi,artifacts" => "json",
            "--out-dir" => {
                if i.next().ok_or(Decline::Missing)? != out {
                    return Err(Decline::Layout);
                }
                arg
            }
            "-L" => {
                if i.next()
                    .ok_or(Decline::Missing)?
                    .strip_prefix("dependency=")
                    != Some(out)
                {
                    return Err(Decline::Layout);
                }
                arg
            }
            "--check-cfg" => match i.next().ok_or(Decline::Missing)? {
                "cfg(docsrs,test)" => "docsrs",
                "cfg(feature, values())" => "features",
                _ => return Err(Decline::Unsupported),
            },
            "--cap-lints" if i.next().ok_or(Decline::Missing)? == "allow" => arg,
            "-C" => {
                let (k, v) = i
                    .next()
                    .ok_or(Decline::Missing)?
                    .split_once('=')
                    .ok_or(Decline::Unsupported)?;
                let hex = |s: &str| {
                    !s.is_empty()
                        && s.len() <= 32
                        && s.bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                };
                match (k, v) {
                    ("embed-bitcode", "no")
                    | ("codegen-units", "1")
                    | ("debuginfo", "0" | "1" | "2") => (),
                    ("metadata", v) if hex(v) => (),
                    ("extra-filename", v) if v.strip_prefix('-').is_some_and(hex) => {
                        suffix = Some(v);
                    }
                    _ => return Err(Decline::Unsupported),
                }
                k
            }
            s if (s == "src/lib.rs" || s.ends_with("/src/lib.rs"))
                && !s.starts_with(['-', '@'])
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b)) =>
            {
                source = Some(s);
                "source"
            }
            _ => return Err(Decline::Unsupported),
        };
        if !seen.insert(key) {
            return Err(Decline::Duplicate);
        }
    }
    for key in [
        "--crate-type",
        "edition",
        "--error-format=json",
        "json",
        "--emit=dep-info,metadata,link",
        "--out-dir",
        "-L",
        "metadata",
        "codegen-units",
    ] {
        if !seen.contains(key) {
            return Err(Decline::Missing);
        }
    }
    let name = name.ok_or(Decline::Missing)?;
    let stem = format!("{}{}", name, suffix.ok_or(Decline::Missing)?);
    Ok(Call {
        name,
        source: Path::new(source.ok_or(Decline::Missing)?),
        names: [
            format!("{stem}.d"),
            format!("lib{stem}.rmeta"),
            format!("lib{stem}.rlib"),
        ],
    })
}
