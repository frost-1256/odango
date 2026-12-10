//! Config file hot reload: an inotify watch on the file's directory.
//!
//! The directory is watched rather than the file because editors and
//! home-manager replace the file (write a new one, rename or relink it over
//! the old) instead of writing it in place.

use std::mem::MaybeUninit;
use std::path::Path;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::io::Errno;

/// Changes arriving within this window are reported once.
const SETTLE: Duration = Duration::from_millis(40);

/// Call `changed` (on a background thread) whenever `path` is written,
/// replaced or removed. Returns `false` if the directory can't be watched
/// (for example it doesn't exist).
pub fn watch(path: &Path, changed: impl Fn() + Send + 'static) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let name = name.as_encoded_bytes().to_vec();
    let Ok(fd) = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK) else {
        return false;
    };
    let flags = WatchFlags::CLOSE_WRITE
        | WatchFlags::MOVED_TO
        | WatchFlags::CREATE
        | WatchFlags::DELETE
        | WatchFlags::MOVED_FROM;
    if inotify::add_watch(&fd, dir, flags).is_err() {
        return false;
    }
    std::thread::Builder::new()
        .name("odango-config".into())
        .spawn(move || {
            let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
            let settle = Timespec {
                tv_sec: 0,
                tv_nsec: SETTLE.as_nanos() as _,
            };
            let mut pending = false;
            loop {
                let timeout = pending.then_some(&settle);
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                match poll(&mut fds, timeout) {
                    Ok(0) => {
                        // Quiet for SETTLE after a change: report it.
                        pending = false;
                        changed();
                        continue;
                    }
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(_) => return,
                }
                let mut reader = inotify::Reader::new(&fd, &mut buf);
                loop {
                    match reader.next() {
                        Ok(ev) => {
                            if ev.file_name().is_some_and(|n| n.to_bytes() == name) {
                                pending = true;
                            }
                        }
                        Err(Errno::AGAIN | Errno::INTR) => break,
                        Err(_) => return,
                    }
                }
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    #[test]
    fn reports_writes_and_replacements_once() {
        let dir = std::env::temp_dir().join(format!("odango-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let (tx, rx) = mpsc::channel();
        assert!(super::watch(&path, move || tx.send(()).unwrap()));

        // Unrelated files are ignored.
        std::fs::write(dir.join("other"), "x").unwrap();
        // Write in place, then replace by rename: two changes within the
        // settle window are one report.
        std::fs::write(&path, "a").unwrap();
        std::fs::write(dir.join("tmp"), "b").unwrap();
        std::fs::rename(dir.join("tmp"), &path).unwrap();
        let wait = std::time::Duration::from_secs(2);
        rx.recv_timeout(wait).expect("change reported");
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );

        std::fs::write(&path, "c").unwrap();
        rx.recv_timeout(wait).expect("second change reported");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
