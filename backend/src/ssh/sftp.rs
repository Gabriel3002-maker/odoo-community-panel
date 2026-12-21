//! File copy over SFTP, into and out of an environment's addons folder. It works through the same
//! kind of commands the panel's editor uses, with the same guard: nothing outside the folder, no
//! `.git`, no symbolic links that lead out. Files are held in memory while open and written in one
//! piece when closed, so a cut connection never leaves a half-written module.

use crate::{models::instance, AppState};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode, Version,
};
use std::collections::HashMap;

/// Largest file this door moves, in bytes; the whole file sits in memory meanwhile.
const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_HANDLES: usize = 64;

/// Finds `$p`, an existing path inside the folder (symbolic links followed, and checked).
const FIND: &str = r#"R=/mnt/extra-addons
p=$(realpath -e -- "$R/$1" 2>/dev/null) || exit 2
case "$p" in "$R"|"$R"/*) ;; *) exit 3;; esac
"#;

/// Finds `$d` (the existing folder that holds the last part of the path) and `$t`, the path itself,
/// which may not exist yet; a link in its place must not lead out either.
const PARENT: &str = r#"R=/mnt/extra-addons
d=$(realpath -e -- "$R/$(dirname -- "$1")" 2>/dev/null) || exit 2
case "$d" in "$R"|"$R"/*) ;; *) exit 3;; esac
[ -d "$d" ] || exit 2
n=$(basename -- "$1")
t="$d/$n"
if [ -L "$t" ]; then
  l=$(realpath -m -- "$t")
  case "$l" in "$R"/*) ;; *) exit 3;; esac
fi
"#;

enum Open {
    Dir {
        rel: String,
        done: bool,
    },
    File {
        rel: String,
        data: Vec<u8>,
        writable: bool,
        append: bool,
        dirty: bool,
    },
}

pub struct Sftp {
    s: AppState,
    env: instance::Model,
    handles: HashMap<String, Open>,
    next: u64,
}

/// A path as the client wrote it, made absolute and free of `.` and `..` (which cannot climb above the
/// root). `None` for anything that must not be touched.
fn clean(path: &str) -> Option<String> {
    if path.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            ".git" => return None,
            p => parts.push(p),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// What the scripts take: the path without its leading slash ("" is the folder itself).
fn rel(clean_path: &str) -> &str {
    clean_path.trim_start_matches('/')
}

fn status(id: u32, code: StatusCode, message: &str) -> Status {
    Status {
        id,
        status_code: code,
        error_message: message.to_string(),
        language_tag: "es".to_string(),
    }
}

fn from_exit(code: i64) -> StatusCode {
    match code {
        2 => StatusCode::NoSuchFile,
        3 => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

impl Sftp {
    pub fn new(s: AppState, env: instance::Model) -> Self {
        Sftp {
            s,
            env,
            handles: HashMap::new(),
            next: 0,
        }
    }

    async fn run(
        &self,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        root: bool,
    ) -> Result<(i64, Vec<u8>), StatusCode> {
        self.s
            .orchestrator
            .odoo_exec(&self.env.name, script, args, stdin, root.then_some("root"))
            .await
            .map(|(code, out, _)| (code, out))
            .map_err(|e| {
                log::warn!("sftp: error de docker: {e}");
                StatusCode::Failure
            })
    }

    fn new_handle(&mut self, open: Open) -> Result<String, StatusCode> {
        if self.handles.len() >= MAX_HANDLES {
            return Err(StatusCode::Failure);
        }
        self.next += 1;
        let key = format!("h{}", self.next);
        self.handles.insert(key.clone(), open);
        Ok(key)
    }

    async fn attributes(&self, path: &str) -> Result<FileAttributes, StatusCode> {
        let path = clean(path).ok_or(StatusCode::PermissionDenied)?;
        let script = format!("{FIND}stat -c '%f %s %u %g %Y %X' -- \"$p\"");
        let (code, out) = self.run(&script, &[rel(&path)], None, false).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        parse_stat(&String::from_utf8_lossy(&out)).ok_or(StatusCode::Failure)
    }

    /// Writes a file that was held in memory.
    async fn flush(&self, relative: &str, data: &[u8]) -> Result<(), StatusCode> {
        let script = format!(
            "{PARENT}tmp=$(mktemp \"$d/.sftp.XXXXXX\") || exit 5\ntrap 'rm -f \"$tmp\"' EXIT\n\
             head -c \"$2\" > \"$tmp\"\n[ \"$(stat -c %s \"$tmp\")\" -eq \"$2\" ] || exit 5\n\
             if [ -e \"$t\" ]; then chmod --reference=\"$t\" \"$tmp\"; chown --reference=\"$t\" \"$tmp\"; \
             else chmod 644 \"$tmp\"; chown --reference=\"$d\" \"$tmp\"; fi\n\
             mv -f -- \"$tmp\" \"$t\""
        );
        let size = data.len().to_string();
        let (code, _) = self.run(&script, &[relative, &size], Some(data), true).await?;
        if code == 0 {
            Ok(())
        } else {
            Err(from_exit(code))
        }
    }
}

/// `%f %s %u %g %Y %X` of `stat`: mode in hexadecimal, size, owner, group, modified, accessed.
fn parse_stat(text: &str) -> Option<FileAttributes> {
    let mut it = text.split_whitespace();
    let mode = u32::from_str_radix(it.next()?, 16).ok()?;
    let size: u64 = it.next()?.parse().ok()?;
    let uid: u32 = it.next()?.parse().ok()?;
    let gid: u32 = it.next()?.parse().ok()?;
    let mtime: u32 = it.next()?.parse().ok()?;
    let atime: u32 = it.next()?.parse().ok()?;
    Some(FileAttributes {
        size: Some(size),
        uid: Some(uid),
        gid: Some(gid),
        permissions: Some(mode),
        atime: Some(atime),
        mtime: Some(mtime),
        ..Default::default()
    })
}

/// The entries of `find -printf '%f\0%y\0%s\0%m\0%U\0%G\0%T@\0'`.
fn parse_listing(out: &[u8]) -> Vec<File> {
    let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let mut files = Vec::new();
    for entry in fields.chunks(7).filter(|c| c.len() == 7) {
        let text = |i: usize| String::from_utf8_lossy(entry[i]).into_owned();
        let kind = match text(1).as_str() {
            "d" => 0o040000,
            "l" => 0o120000,
            _ => 0o100000,
        };
        let perms = u32::from_str_radix(&text(3), 8).unwrap_or(0o644);
        let attrs = FileAttributes {
            size: text(2).parse().ok(),
            uid: text(4).parse().ok(),
            gid: text(5).parse().ok(),
            permissions: Some(kind | perms),
            mtime: text(6).split('.').next().and_then(|t| t.parse().ok()),
            ..Default::default()
        };
        files.push(File::new(text(0), attrs));
    }
    files
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let path = clean(&path).ok_or(StatusCode::PermissionDenied)?;
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        Ok(Attrs {
            id,
            attrs: self.attributes(&path).await?,
        })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let path = match self.handles.get(&key) {
            Some(Open::Dir { rel, .. }) | Some(Open::File { rel, .. }) => rel.clone(),
            None => return Err(StatusCode::Failure),
        };
        Ok(Attrs {
            id,
            attrs: self.attributes(&path).await?,
        })
    }

    async fn setstat(&mut self, id: u32, _path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        // Times and modes sent by `scp -p` or `rsync` are accepted and left alone.
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn fsetstat(&mut self, id: u32, _handle: SftpHandle, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let path = clean(&path).ok_or(StatusCode::PermissionDenied)?;
        let script = format!("{FIND}[ -d \"$p\" ] || exit 4");
        let (code, _) = self.run(&script, &[rel(&path)], None, false).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        let key = self.new_handle(Open::Dir {
            rel: rel(&path).to_string(),
            done: false,
        })?;
        Ok(Handle { id, handle: key.into() })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let path = match self.handles.get_mut(&key) {
            Some(Open::Dir { done: true, .. }) => return Err(StatusCode::Eof),
            Some(Open::Dir { rel, done }) => {
                *done = true;
                rel.clone()
            }
            _ => return Err(StatusCode::Failure),
        };
        let script = format!(
            "{FIND}cd \"$p\" && find . -mindepth 1 -maxdepth 1 -not -name .git -printf '%f\\0%y\\0%s\\0%m\\0%U\\0%G\\0%T@\\0'"
        );
        let (code, out) = self.run(&script, &[&path], None, false).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        let files = parse_listing(&out);
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = clean(&filename).ok_or(StatusCode::PermissionDenied)?;
        let relative = rel(&path).to_string();
        if relative.is_empty() {
            return Err(StatusCode::Failure);
        }
        let writable = pflags.contains(OpenFlags::WRITE);
        let script =
            format!("{FIND}[ -f \"$p\" ] || exit 4\n[ \"$(stat -c %s \"$p\")\" -le {MAX_FILE} ] || exit 6\ncat \"$p\"");
        let (code, out) = self.run(&script, &[&relative], None, false).await?;
        let data = match code {
            0 if pflags.contains(OpenFlags::EXCLUDE) && pflags.contains(OpenFlags::CREATE) => {
                return Err(StatusCode::Failure)
            }
            0 if writable && pflags.contains(OpenFlags::TRUNCATE) => Vec::new(),
            0 => out,
            2 if writable && pflags.contains(OpenFlags::CREATE) => {
                // A new file needs a folder to live in.
                let check = format!("{PARENT}exit 0");
                let (parent, _) = self.run(&check, &[&relative], None, true).await?;
                if parent != 0 {
                    return Err(from_exit(parent));
                }
                Vec::new()
            }
            other => return Err(from_exit(other)),
        };
        let key = self.new_handle(Open::File {
            rel: relative,
            data,
            writable,
            append: pflags.contains(OpenFlags::APPEND),
            // A new or truncated file is written even if nothing is put in it.
            dirty: writable && (pflags.contains(OpenFlags::TRUNCATE) || code != 0),
        })?;
        Ok(Handle { id, handle: key.into() })
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let Some(Open::File { data, .. }) = self.handles.get(&key) else {
            return Err(StatusCode::Failure);
        };
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= data.len() {
            return Err(StatusCode::Eof);
        }
        let end = start.saturating_add(len as usize).min(data.len());
        Ok(Data {
            id,
            data: data[start..end].to_vec(),
        })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, bytes: Vec<u8>) -> Result<Status, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let Some(Open::File {
            data,
            writable: true,
            append,
            dirty,
            ..
        }) = self.handles.get_mut(&key)
        else {
            return Err(StatusCode::PermissionDenied);
        };
        let start = if *append {
            data.len()
        } else {
            usize::try_from(offset).map_err(|_| StatusCode::Failure)?
        };
        let end = start.checked_add(bytes.len()).ok_or(StatusCode::Failure)?;
        if end > MAX_FILE {
            return Err(StatusCode::Failure);
        }
        if data.len() < end {
            data.resize(end, 0);
        }
        data[start..end].copy_from_slice(&bytes);
        *dirty = true;
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        match self.handles.remove(&key) {
            Some(Open::File {
                rel, data, dirty: true, ..
            }) => self.flush(&rel, &data).await?,
            Some(_) => {}
            None => return Err(StatusCode::Failure),
        }
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        let path = clean(&filename).ok_or(StatusCode::PermissionDenied)?;
        let script = format!(
            "{PARENT}[ -e \"$t\" ] || [ -L \"$t\" ] || exit 2\n[ -d \"$t\" ] && [ ! -L \"$t\" ] && exit 4\nrm -f -- \"$t\""
        );
        let (code, _) = self.run(&script, &[rel(&path)], None, true).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        let path = clean(&path).ok_or(StatusCode::PermissionDenied)?;
        let script = format!("{PARENT}mkdir -- \"$t\" && chown --reference=\"$d\" \"$t\"");
        let (code, _) = self.run(&script, &[rel(&path)], None, true).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        let path = clean(&path).ok_or(StatusCode::PermissionDenied)?;
        if rel(&path).is_empty() {
            return Err(StatusCode::PermissionDenied);
        }
        let script = format!("{PARENT}rmdir -- \"$t\"");
        let (code, _) = self.run(&script, &[rel(&path)], None, true).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn rename(&mut self, id: u32, oldpath: SftpString, newpath: SftpString) -> Result<Status, Self::Error> {
        let old = clean(&oldpath).ok_or(StatusCode::PermissionDenied)?;
        let new = clean(&newpath).ok_or(StatusCode::PermissionDenied)?;
        if rel(&old).is_empty() || rel(&new).is_empty() {
            return Err(StatusCode::PermissionDenied);
        }
        // The same two checks twice: where the thing is, and where it is going.
        let script = format!(
            "{PARENT}from=\"$t\"\n[ -e \"$from\" ] || [ -L \"$from\" ] || exit 2\nset -- \"$2\"\n{PARENT}mv -T -- \"$from\" \"$t\""
        );
        let (code, _) = self.run(&script, &[rel(&old), rel(&new)], None, true).await?;
        if code != 0 {
            return Err(from_exit(code));
        }
        Ok(status(id, StatusCode::Ok, "Ok"))
    }

    async fn readlink(&mut self, _id: u32, _path: SftpString) -> Result<Name, Self::Error> {
        Err(StatusCode::PermissionDenied)
    }

    async fn symlink(
        &mut self,
        _id: u32,
        _linkpath: SftpString,
        _targetpath: SftpString,
    ) -> Result<Status, Self::Error> {
        // A link made here could point out of the folder.
        Err(StatusCode::PermissionDenied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_climb_out_or_reach_git() {
        assert_eq!(clean("/").as_deref(), Some("/"));
        assert_eq!(clean("").as_deref(), Some("/"));
        assert_eq!(clean("a/./b//c").as_deref(), Some("/a/b/c"));
        assert_eq!(clean("/a/../../etc/passwd").as_deref(), Some("/etc/passwd"));
        assert_eq!(clean("../../x").as_deref(), Some("/x"));
        assert_eq!(clean("/mod/.git/config"), None);
        assert_eq!(clean(".git"), None);
        assert_eq!(clean("a\0b"), None);
        assert_eq!(rel("/a/b"), "a/b");
        assert_eq!(rel("/"), "");
    }

    #[test]
    fn stat_and_listing_output_are_read() {
        let a = parse_stat("81a4 1234 101 101 1700000000 1700000100\n").unwrap();
        assert_eq!(
            (a.size, a.permissions, a.mtime),
            (Some(1234), Some(0o100644), Some(1_700_000_000))
        );
        assert!(parse_stat("nada").is_none());
        let out = b"mod\x00d\x004096\x00755\x00101\x00101\x001700000000.5\x00a.py\x00f\x00120\x00644\x00101\x00101\x001700000001.0\x00";
        let files = parse_listing(out);
        assert_eq!(files.len(), 2);
        assert!(files[0].attrs.is_dir() && !files[1].attrs.is_dir());
        assert_eq!(files[1].attrs.size, Some(120));
        assert!(parse_listing(b"").is_empty());
    }
}
