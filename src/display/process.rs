//! The real player: the `mediadeck-player` program as a child process, spoken to in JSON lines
//! on its stdin and stdout. Its stderr goes to the log, and a video's sound comes back on a
//! pipe that the player has as file descriptor 3.

use crate::application::screen::{PlayerLink, PlayerProcess, VideoOutput};
use crate::domain::screen::{PlayerCommand, PlayerEvent, SOUND_FD};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// The DRM cards (screens) of the board, where they are in this container.
pub fn drm_cards() -> Vec<String> {
    let mut cards = Vec::new();
    for dir in ["/dev/dri", "/host/dev/dri"] {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with("card") {
                cards.push(e.path().display().to_string());
            }
        }
    }
    cards.sort();
    cards
}

pub struct ChildPlayer {
    pub program: PathBuf,
}

impl ChildPlayer {
    /// `MEDIADECK_PLAYER`, else `mediadeck-player` next to this program.
    pub fn find() -> ChildPlayer {
        let program = std::env::var_os("MEDIADECK_PLAYER").map(PathBuf::from).unwrap_or_else(|| {
            let exe = std::env::current_exe().unwrap_or_default();
            exe.with_file_name("mediadeck-player")
        });
        ChildPlayer { program }
    }
}

impl PlayerProcess for ChildPlayer {
    fn missing(&self) -> Option<String> {
        (!self.program.is_file())
            .then(|| format!("the video player ({}) is not installed: this build has no video", self.program.display()))
    }

    fn spawn(&self, output: &VideoOutput) -> std::io::Result<PlayerLink> {
        let mut command = tokio::process::Command::new(&self.program);
        if let Some(connector) = &output.connector {
            command.arg("--connector").arg(connector);
        }
        let (sound, sound_in) = pipe()?;
        let write_end = sound_in.as_raw_fd();
        // SAFETY: only async-signal-safe calls between fork and exec. dup2 leaves the new
        // descriptor open across exec; when the pipe already is fd 3, clear its close-on-exec.
        unsafe {
            command.pre_exec(move || {
                let done = if write_end == SOUND_FD {
                    libc::fcntl(SOUND_FD, libc::F_SETFD, 0)
                } else {
                    libc::dup2(write_end, SOUND_FD)
                };
                if done < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child =
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
        // Only the player writes: the pipe ends when it does.
        drop(sound_in);
        let mut stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    log::info!("player: {}", without_queries(&line));
                }
            });
        }
        let (commands, mut wanted) = mpsc::unbounded_channel::<PlayerCommand>();
        let (told, events) = mpsc::unbounded_channel::<PlayerEvent>();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                tokio::select! {
                    command = wanted.recv() => {
                        let Some(command) = command else { break };
                        let mut line = serde_json::to_string(&command).unwrap_or_default();
                        line.push('\n');
                        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                            break;
                        }
                    }
                    line = lines.next_line() => match line {
                        Ok(Some(line)) => match serde_json::from_str::<PlayerEvent>(&line) {
                            Ok(event) => {
                                if told.send(event).is_err() {
                                    break;
                                }
                            }
                            Err(e) => log::debug!("player said something else ({e}): {line}"),
                        },
                        _ => break,
                    },
                }
            }
            // Stopped, or no longer wanted: it ends either way.
            let _ = child.kill().await;
        });
        Ok(PlayerLink { commands, events, sound: Arc::new(sound) })
    }
}

/// A pipe, both ends closed on exec: (read end, write end).
pub fn pipe() -> std::io::Result<(File, File)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors pipe2 writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just opened and belong to nothing else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    Ok((File::from(read), File::from(write)))
}

/// The line with every URL's query string cut off: GStreamer's errors name the whole URL,
/// which may hold an access token.
fn without_queries(line: &str) -> String {
    line.split(' ')
        .map(|word| if word.contains("://") { crate::domain::screen::shown_uri(word) } else { word.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
#[test]
fn urls_in_the_log_lose_their_tokens() {
    assert_eq!(
        without_queries("Could not open resource for reading: URL: https://ha/api/x.jpg?authSig=secret now"),
        "Could not open resource for reading: URL: https://ha/api/x.jpg now"
    );
}
