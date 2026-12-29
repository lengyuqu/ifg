use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const OUTPUT_LIMIT: u64 = 32 * 1024 * 1024;

pub(super) struct Observed {
    pub code: Option<i32>,
    pub output: Option<Vec<u8>>,
}

impl Observed {
    pub fn passed(&self) -> bool {
        self.code == Some(0) && self.output.is_some()
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.output.as_deref()
    }
}

pub(super) fn observe(mut command: Command, timeout: Duration) -> Observed {
    capture(&mut command, timeout).unwrap_or(Observed {
        code: None,
        output: None,
    })
}

fn capture(command: &mut Command, timeout: Duration) -> Option<Observed> {
    let mut output = tempfile::tempfile().ok()?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .stderr(output.try_clone().ok()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    while output
        .metadata()
        .is_ok_and(|metadata| metadata.len() <= OUTPUT_LIMIT)
        && Instant::now() < deadline
    {
        match child.try_wait() {
            Ok(Some(status)) => {
                output.seek(SeekFrom::Start(0)).ok()?;
                let mut bytes = Vec::new();
                output.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).ok()?;
                return Some(Observed {
                    code: status.code(),
                    output: (bytes.len() as u64 <= OUTPUT_LIMIT).then_some(bytes),
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(_) => break,
        }
    }
    #[cfg(unix)]
    if let Some(pid) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(super) fn read_transcript(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > OUTPUT_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= OUTPUT_LIMIT).then_some(bytes)
}

pub(super) fn hash_file(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}
