use super::isolated_lbc;

#[test]
fn tui_requires_a_terminal_before_loading_config_and_keeps_stdout_empty() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("broken.toml");
    std::fs::write(&config, "this is not TOML").unwrap();
    let output = isolated_lbc(home.path())
        .arg("tui")
        .env("LBC_CONFIG", config)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("interactive stdin and stdout"), "{error}");
    assert!(error.contains("--json"), "{error}");
    assert!(!home.path().join(".lbc").exists());
    assert!(!home.path().join("data").exists());
}

#[test]
fn tui_help_is_headless_and_json_remains_on_existing_commands() {
    let home = tempfile::tempdir().unwrap();
    let output = isolated_lbc(home.path())
        .args(["tui", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--project"));
    let output = isolated_lbc(home.path())
        .args(["tui", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[cfg(unix)]
mod pty {
    use super::*;
    use std::{
        fs::File,
        io::Write,
        os::fd::{AsRawFd, FromRawFd},
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    fn terminal() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            },
            0
        );
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
    }

    fn mode(file: &File) -> libc::termios {
        let mut mode = std::mem::MaybeUninit::uninit();
        assert_eq!(
            unsafe { libc::tcgetattr(file.as_raw_fd(), mode.as_mut_ptr()) },
            0
        );
        unsafe { mode.assume_init() }
    }

    #[test]
    fn quit_keys_and_termination_signals_restore_the_original_terminal_mode() {
        for signal in [
            None,
            Some(0),
            Some(libc::SIGINT),
            Some(libc::SIGTERM),
            Some(libc::SIGHUP),
        ] {
            let home = tempfile::tempdir().unwrap();
            let (mut master, slave) = terminal();
            let original = mode(&slave);
            let mut child = isolated_lbc(home.path())
                .arg("tui")
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while mode(&slave).c_lflag & libc::ICANON != 0 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            let raw = mode(&slave).c_lflag & libc::ICANON == 0;
            if !raw {
                let _ = child.kill();
            }
            assert!(raw, "TUI never entered keyboard input mode");
            match signal {
                None => master.write_all(b"q").unwrap(),
                Some(0) => master.write_all(b"\x03").unwrap(),
                Some(signal) => {
                    assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, signal) }, 0)
                }
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("TUI did not exit after {signal:?}");
                }
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(
                status.code(),
                Some(
                    signal
                        .filter(|value| *value > 0)
                        .map_or(0, |signal| 128 + signal)
                )
            );
            let restored = mode(&slave);
            assert_eq!(restored.c_iflag, original.c_iflag);
            assert_eq!(restored.c_oflag, original.c_oflag);
            assert_eq!(restored.c_cflag, original.c_cflag);
            assert_eq!(restored.c_lflag, original.c_lflag);
            assert_eq!(restored.c_cc, original.c_cc);
        }
    }

    #[test]
    fn a_pipe_on_either_side_rejects_tui_without_starting_raw_input() {
        let home = tempfile::tempdir().unwrap();
        let (_master, slave) = terminal();
        for terminal_input in [true, false] {
            let mut command = isolated_lbc(home.path());
            command.arg("tui");
            if terminal_input {
                command.stdin(Stdio::from(slave.try_clone().unwrap()));
            } else {
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(slave.try_clone().unwrap()));
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("interactive stdin and stdout")
            );
            assert_ne!(mode(&slave).c_lflag & libc::ICANON, 0);
        }
    }
}
