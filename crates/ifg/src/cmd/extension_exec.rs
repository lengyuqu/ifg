//! Running an installed extension as a child process.
//!
//! The program is spawned directly with [`std::process::Command`]: no shell,
//! no `sh -c`, no string joining. Every argument is handed over as its own
//! `OsString`, so spaces, Chinese text, a leading `-` and shell metacharacters
//! all arrive byte for byte. Stdin, stdout and stderr are inherited, so a
//! program that streams, colours its output or asks a question behaves exactly
//! as it would alone. Its exit status becomes the CLI's: an extension that
//! returns 7 makes `ifg` return 7.
//!
//! Nothing is added to the environment. In particular no IronForge token,
//! `IRONFORGE_*` variable or collaboration session key is injected: the
//! extension is a third-party program running with the user's own local
//! permissions, and it has no more access than the user started it with.

use std::ffi::OsString;
use std::path::Path;

#[cfg(unix)]
use crate::error::AppError;
#[cfg(not(unix))]
use crate::error::{AppError, EXIT_GENERAL};

/// Run `program` with `args` and return the exit code to use. A non-zero
/// status is a normal result, not an error: the program already explained
/// itself on its own stderr, so ifg adds nothing.
pub fn run_program(program: &Path, args: &[OsString]) -> Result<i32, AppError> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .map_err(|error| {
            AppError::Other(format!("could not run {}: {error}", program.display()))
        })?;
    match status.code() {
        Some(code) => Ok(code),
        // Killed by a signal: report the usual 128+signal shell convention so
        // a caller can tell it apart from a normal failure.
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                Ok(128 + status.signal().unwrap_or(0))
            }
            #[cfg(not(unix))]
            {
                Ok(EXIT_GENERAL)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_an_error_and_a_zero_exit_is_success() {
        let missing = Path::new("/nonexistent/ifg-extension");
        let error = run_program(missing, &[]).unwrap_err();
        assert!(error.to_string().contains("could not run"), "{error}");
        #[cfg(unix)]
        {
            let code = run_program(
                Path::new("/bin/sh"),
                &[OsString::from("-c"), OsString::from("exit 0")],
            )
            .unwrap();
            assert_eq!(code, 0);
            let code = run_program(
                Path::new("/bin/sh"),
                &[OsString::from("-c"), OsString::from("exit 7")],
            )
            .unwrap();
            assert_eq!(code, 7);
        }
    }
}
