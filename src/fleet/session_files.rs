//! Files given to a session: an image pasted into its terminal, or files
//! dropped on it. An agent takes a file by its path, so the file is copied to
//! the session's machine and the terminal types where it is.
//!
//! The copies go in the session's own folder there
//! (`~/.muxen/sessions/<name>/files`), which the machine's agent deletes with
//! the session (agent/src/saved.rs). A box's go in its home, the one folder
//! its container shares, and are deleted with the box. A file dropped on a
//! session on this computer isn't copied: only its path is typed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

use super::Engine;
use super::files::Sink;
use super::link::Link;
use super::model::OpProgress;
use super::sessions::SessionInfo;
use crate::config::MachineSpec;
use crate::util;

/// The biggest file a session takes; Copy files does bigger ones.
const MAX_SIZE: u64 = 100 << 20;
const CHUNK: usize = 64 * 1024;
const BLOCK: usize = 512;

/// Something to give a session.
#[derive(Debug, Clone)]
pub enum SessionFile {
    /// A file on this computer.
    Path(PathBuf),
    /// An image from the clipboard, and the extension for its format.
    Image { ext: &'static str, bytes: Arc<Vec<u8>> },
}

impl SessionFile {
    pub fn name(&self) -> String {
        match self {
            SessionFile::Path(p) => p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string()),
            SessionFile::Image { ext, .. } => format!("image.{ext}"),
        }
    }
}

/// What giving a session a file came to.
pub enum Given {
    /// It's on the session's machine already, here.
    Here(String),
    /// It's being copied, as this operation; ends with where it is there.
    Copying { op: u64, job: JoinHandle<Result<String, String>> },
}

impl Engine {
    pub fn give_session(self: &Arc<Self>, session: &SessionInfo, file: SessionFile) -> Result<Given, String> {
        if self.demo_world().is_some() {
            return Err("The demo has no files to copy.".into());
        }
        let (spec, _) = self.machine(&session.machine_id).ok_or_else(|| format!("No machine called {}.", session.machine_id))?;
        if let SessionFile::Path(path) = &file
            && spec.is_local()
            && session.box_id.is_none()
        {
            path.symlink_metadata().map_err(|e| format!("Can't read {}: {e}", file.name()))?;
            return Ok(Given::Here(path.display().to_string()));
        }
        if !session.persistent {
            return Err("This session can't take files: Muxin's agent isn't running it.".into());
        }
        let place = Place::of(session)?;
        let op = self.begin_op("copy", format!("Copy {} to {}", file.name(), session.title), Some(spec.id.clone()), None);
        let cancel = self.op_cancellable(op);
        let me = self.clone();
        let job = self.runtime().spawn(async move {
            let result = me.copy_to_session(op, &spec, &place, &file, &cancel).await;
            if let Ok(path) = &result {
                me.op_log(op, format!("Copied to {path}."));
            }
            me.op_finish(op, result.clone().map(|_| ()));
            result
        });
        Ok(Given::Copying { op, job })
    }

    async fn copy_to_session(self: &Arc<Self>, op: u64, spec: &MachineSpec, place: &Place, file: &SessionFile, cancel: &AtomicBool) -> Result<String, String> {
        spec.refuse_if_disconnected()?;
        // Looked at before the machine is: most of what can be wrong is here.
        let source = Source::open(file).await?;
        let link = self.files_link(spec).await.ok_or_else(|| format!("Giving a session files needs Muxin's agent on {}.", spec.name))?;
        copy(source, file, link, place, cancel, |done, total| self.op_progress(op, OpProgress { done, total: Some(total), rate: None })).await
    }
}

/// Copies it over the machine's link; returns what the session calls it there.
async fn copy((mut source, size): (Source, u64), file: &SessionFile, link: Arc<Link>, place: &Place, cancel: &AtomicBool, progress: impl Fn(u64, u64)) -> Result<String, String> {
    let name = copy_name(&file.name());
    let (mut sink, folder) = Sink::over(link, &place.dir).await?;
    sink.write(&tar_header(&name, size, chrono::Utc::now().timestamp().max(0) as u64)).await?;
    let mut done = 0u64;
    while done < size {
        if cancel.load(Ordering::Relaxed) {
            sink.stop();
            return Err("Stopped.".into());
        }
        let chunk = source.next(size - done).await.map_err(|e| format!("Can't read {}: {e}", file.name()))?;
        if chunk.is_empty() {
            sink.stop();
            return Err(format!("{} changed while it was being copied.", file.name()));
        }
        sink.write(&chunk).await?;
        done += chunk.len() as u64;
        progress(done, size);
    }
    // The last block filled up, then the end of the archive: two empty ones.
    let fill = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
    sink.write(&vec![0; fill + 2 * BLOCK]).await?;
    sink.finish().await?;
    let folder = place.seen_as.unwrap_or(&folder);
    let slash = if folder.contains('\\') && !folder.starts_with('/') { '\\' } else { '/' };
    Ok(format!("{folder}{slash}{name}"))
}

/// For the tests against a real agent (link_e2e.rs): a file into a session
/// over `link`, stopped at once when `cancelled`.
#[cfg(test)]
pub(super) async fn copy_over(link: Arc<Link>, session: &str, file: SessionFile, cancelled: bool) -> Result<String, String> {
    let place = Place { dir: format!("~/.muxen/sessions/{session}/files"), seen_as: None };
    copy(Source::open(&file).await?, &file, link, &place, &AtomicBool::new(cancelled), |_, _| {}).await
}

/// Where a session's files go.
struct Place {
    /// The folder on its machine.
    dir: String,
    /// What the session calls it, when that isn't where it is (a box).
    seen_as: Option<&'static str>,
}

impl Place {
    fn of(session: &SessionInfo) -> Result<Place, String> {
        let folder = |name: &str| !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', '\0']);
        match &session.box_id {
            Some(id) if folder(id) => Ok(Place { dir: format!("~/muxen/boxes/{id}/home/.muxin/files"), seen_as: Some("/home/box/.muxin/files") }),
            None if folder(&session.name) => Ok(Place { dir: format!("~/.muxen/sessions/{}/files", session.name), seen_as: None }),
            _ => Err("This session can't take files.".into()),
        }
    }
}

enum Source {
    File(tokio::fs::File),
    Bytes(Arc<Vec<u8>>, usize),
}

impl Source {
    /// Opens it; also returns its size.
    async fn open(file: &SessionFile) -> Result<(Source, u64), String> {
        let (source, size) = match file {
            SessionFile::Image { bytes, .. } => (Source::Bytes(bytes.clone(), 0), bytes.len() as u64),
            SessionFile::Path(path) => {
                let cant = |e: std::io::Error| format!("Can't read {}: {e}", file.name());
                // Before opening it: opening a pipe would wait for its other end.
                let meta = tokio::fs::metadata(path).await.map_err(cant)?;
                if meta.is_dir() {
                    return Err(format!("{} is a folder. Use Copy files for folders.", file.name()));
                }
                if !meta.is_file() {
                    return Err(format!("{} isn't a file.", file.name()));
                }
                (Source::File(tokio::fs::File::open(path).await.map_err(cant)?), meta.len())
            }
        };
        if size > MAX_SIZE {
            return Err(format!("{} is {}. Use Copy files for more than {}.", file.name(), util::bytes(size), util::bytes(MAX_SIZE)));
        }
        Ok((source, size))
    }

    /// The next piece, at most `left` bytes; empty at the end.
    async fn next(&mut self, left: u64) -> std::io::Result<Vec<u8>> {
        let most = left.min(CHUNK as u64) as usize;
        match self {
            Source::File(f) => {
                let mut buf = vec![0; most];
                let n = f.read(&mut buf).await?;
                buf.truncate(n);
                Ok(buf)
            }
            Source::Bytes(bytes, at) => {
                let end = (*at + most).min(bytes.len());
                let piece = bytes[*at..end].to_vec();
                *at = end;
                Ok(piece)
            }
        }
    }
}

/// A copy's name: when it was made and a number, so no two are the same, then
/// the file's own, without what a prompt or a shell would trip on.
fn copy_name(name: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{n}-{}", chrono::Local::now().format("%m%d-%H%M%S"), plain_name(name))
}

fn plain_name(name: &str) -> String {
    let plain = |s: &str, most: usize| {
        let mut out = String::new();
        for c in s.chars() {
            let c = match c {
                c if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') => c,
                c if c.is_ascii() => '-',
                // Accents a Mac keeps apart from their letters, and the like.
                _ => continue,
            };
            // (A tar header has room for 100 bytes.)
            if out.len() + c.len_utf8() > most {
                break;
            }
            if c != '-' || !out.ends_with('-') {
                out.push(c);
            }
        }
        out.trim_matches('-').to_string()
    };
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, plain(ext, 12)),
        _ => (name, String::new()),
    };
    let stem = Some(plain(stem, 48)).filter(|s| !s.is_empty()).unwrap_or_else(|| "file".into());
    if ext.is_empty() { stem } else { format!("{stem}.{ext}") }
}

/// The ustar header of a file only its owner can read.
fn tar_header(name: &str, size: u64, modified: u64) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, name.as_bytes());
    put(100, b"0000600\0");
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{size:011o}\0").as_bytes());
    put(136, format!("{modified:011o}\0").as_bytes());
    // The checksum counts itself as spaces.
    put(148, b"        ");
    put(156, b"0");
    put(257, b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| *b as u32).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

/// A path as typed at a prompt: spaces and the like escaped, as other
/// terminals do for a dropped file. None when it has control characters: a
/// newline in it would press Enter.
pub fn typed(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    if !path.starts_with('/') {
        // Windows, where a backslash is part of the path.
        return Some(if path.contains(char::is_whitespace) { format!("\"{path}\"") } else { path.to_string() });
    }
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii() && !c.is_ascii_alphanumeric() && !"/._-+:@%,=".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_and_keep_their_extension() {
        assert_eq!(plain_name("Screenshot 2026-12-23 at 10.15.png"), "Screenshot-2026-12-23-at-10.15.png");
        assert_eq!(plain_name("знімок екрана.jpg"), "знімок-екрана.jpg");
        assert_eq!(plain_name("a'b;$(rm) \n.txt"), "a-b-rm.txt");
        assert_eq!(plain_name(".env"), ".env");
        assert_eq!(plain_name("???"), "file");
        let long = plain_name(&format!("{}.png", "й".repeat(300)));
        assert!(long.len() <= 61 && long.ends_with(".png"), "{long}");
        // With the time and the number, it still fits a tar header.
        assert!(copy_name(&"x".repeat(300)).len() < 100);
        assert_ne!(copy_name("a.png"), copy_name("a.png"));
    }

    #[test]
    fn typed_paths_never_press_enter() {
        assert_eq!(typed("/home/me/a.png").as_deref(), Some("/home/me/a.png"));
        assert_eq!(typed("/home/me/my shot (1).png").as_deref(), Some(r"/home/me/my\ shot\ \(1\).png"));
        assert_eq!(typed("/tmp/$(id)'").as_deref(), Some(r"/tmp/\$\(id\)\'"));
        assert_eq!(typed(r"C:\Users\Me\a b.png").as_deref(), Some(r#""C:\Users\Me\a b.png""#));
        assert_eq!(typed("/tmp/a\nrm -rf b"), None);
        assert_eq!(typed("/tmp/a\x1b[201~"), None);
    }

    /// The stream a copy sends is one the machine's `tar` takes.
    #[cfg(unix)]
    #[test]
    fn tar_unpacks_what_a_copy_sends() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxin-session-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size) in [("знімок.png", 1000usize), ("full.bin", 1024), ("empty.txt", 0)] {
            let body = vec![7u8; size];
            let mut child = std::process::Command::new("tar").arg("-C").arg(&dir).args(["-xf", "-"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&tar_header(name, size as u64, 1_700_000_000)).unwrap();
            stdin.write_all(&body).unwrap();
            stdin.write_all(&vec![0; (BLOCK - size % BLOCK) % BLOCK + 2 * BLOCK]).unwrap();
            drop(stdin);
            assert!(child.wait().unwrap().success(), "{name}");
            assert!(std::fs::read(dir.join(name)).unwrap() == body, "{name}");
            let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(dir.join(name)).unwrap().permissions());
            assert_eq!(mode & 0o077, 0, "{name} is private");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn folders_and_missing_files_say_so() {
        let dir = std::env::temp_dir();
        let e = Source::open(&SessionFile::Path(dir.clone())).await.err().unwrap();
        assert!(e.contains("is a folder"), "{e}");
        let e = Source::open(&SessionFile::Path(dir.join("muxin-not-there.png"))).await.err().unwrap();
        assert!(e.starts_with("Can't read muxin-not-there.png"), "{e}");
    }
}
