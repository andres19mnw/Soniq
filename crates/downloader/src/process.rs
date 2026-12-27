//! Runner de procesos externos silenciosos (`CREATE_NO_WINDOW` en Windows).

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::DownloadError;
#[cfg(test)]
use crate::error::ErrorClass;

const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Resultado de la ejecución de un proceso externo.
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    pub cancelled: bool,
}

/// Ejecuta un comando de forma silenciosa y captura su salida.
///
/// En Windows se aplica `CREATE_NO_WINDOW` para evitar ventanas negras.
/// No hay servidores ni terminales visibles.
pub fn run_silent(
    program: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<ProcessOutput, DownloadError> {
    run_streaming_silent(program, args, timeout, None, |_| {})
}

/// Ejecuta un comando silencioso leyendo `stdout` línea a línea.
///
/// - `on_stdout_line` recibe cada línea (sin `\r`/`\n`) en tiempo real.
/// - `cancelled` permite matar el proceso hijo entre lecturas.
/// - `timeout` mata el proceso y devuelve `DownloadError::Timeout`.
pub fn run_streaming_silent<F>(
    program: &str,
    args: &[&str],
    timeout: Option<Duration>,
    cancelled: Option<&AtomicBool>,
    on_stdout_line: F,
) -> Result<ProcessOutput, DownloadError>
where
    F: FnMut(&str),
{
    run_streaming_silent_controlled(program, args, timeout, cancelled, None, on_stdout_line)
}

/// Variante de [`run_streaming_silent`] que además puede pausar/reanudar el
/// proceso hijo (suspensión/reanudación del proceso en Windows).
pub fn run_streaming_silent_controlled<F>(
    program: &str,
    args: &[&str],
    timeout: Option<Duration>,
    cancelled: Option<&AtomicBool>,
    paused: Option<&AtomicBool>,
    mut on_stdout_line: F,
) -> Result<ProcessOutput, DownloadError>
where
    F: FnMut(&str),
{
    let mut cmd = Command::new(program);
    silent_command(&mut cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| DownloadError::Process {
        tool: program.to_string(),
        message: e.to_string(),
    })?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (line_tx, line_rx) = mpsc::channel::<String>();
    let stdout_handle = thread::spawn(move || {
        let Some(stdout) = stdout else {
            return;
        };
        let mut reader = BufReader::new(stdout);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buffer);
                    let line = text.trim_end_matches(['\r', '\n']).to_string();
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let stderr_handle = thread::spawn(move || {
        let Some(mut stderr) = stderr else {
            return String::new();
        };
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).to_string()
    });

    let deadline = timeout.map(|duration| Instant::now() + duration);
    let mut stdout_buf = String::new();
    let mut last_status = None;
    let mut cancelled_hit = false;
    let mut timed_out = false;
    let mut suspended = false;

    loop {
        while let Ok(line) = line_rx.try_recv() {
            if !stdout_buf.is_empty() {
                stdout_buf.push('\n');
            }
            stdout_buf.push_str(&line);
            on_stdout_line(&line);
        }

        if cancelled
            .map(|flag| flag.load(Ordering::Relaxed))
            .unwrap_or(false)
        {
            cancelled_hit = true;
            kill_child_tree(&mut child);
            break;
        }

        let is_paused = paused
            .map(|flag| flag.load(Ordering::Relaxed))
            .unwrap_or(false);
        if is_paused {
            if !suspended {
                suspend_process(child.id());
                suspended = true;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        if suspended {
            resume_process(child.id());
            suspended = false;
        }

        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                timed_out = true;
                kill_child_tree(&mut child);
                break;
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                last_status = Some(status);
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                kill_child_tree(&mut child);
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(DownloadError::Process {
                    tool: program.to_string(),
                    message: error.to_string(),
                });
            }
        }
    }

    if suspended {
        resume_process(child.id());
    }

    let _ = stdout_handle.join();
    while let Ok(line) = line_rx.try_recv() {
        if !stdout_buf.is_empty() {
            stdout_buf.push('\n');
        }
        stdout_buf.push_str(&line);
        on_stdout_line(&line);
    }
    let stderr = stderr_handle.join().unwrap_or_default();
    let status = match last_status {
        Some(status) => Some(status),
        None => child.wait().ok(),
    };

    if timed_out {
        return Err(DownloadError::Timeout {
            tool: program.to_string(),
            timeout_secs: timeout.unwrap_or_default().as_secs(),
        });
    }

    let success = !cancelled_hit && status.as_ref().map(|exit| exit.success()).unwrap_or(false);

    Ok(ProcessOutput {
        status_code: status.and_then(|exit| exit.code()),
        stdout: stdout_buf,
        stderr,
        success,
        cancelled: cancelled_hit,
    })
}

/// Ejecuta un comando de forma silenciosa y devuelve las líneas de stdout.
pub fn run_silent_lines(
    program: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<Vec<String>, DownloadError> {
    let output = run_silent(program, args, timeout)?;
    Ok(output
        .stdout
        .lines()
        .map(|l| l.to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Suspende el proceso hijo (solo Windows; en otros sistemas es no-op).
fn suspend_process(pid: u32) {
    #[cfg(windows)]
    unsafe {
        let handle = OpenProcess(0x0800, 0, pid); // PROCESS_SUSPEND_RESUME
        if !handle.is_null() {
            NtSuspendProcess(handle);
            CloseHandle(handle);
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// Reanuda el proceso hijo (solo Windows; en otros sistemas es no-op).
fn resume_process(pid: u32) {
    #[cfg(windows)]
    unsafe {
        let handle = OpenProcess(0x0800, 0, pid);
        if !handle.is_null() {
            NtResumeProcess(handle);
            CloseHandle(handle);
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

#[cfg(windows)]
#[link(name = "ntdll")]
extern "system" {
    fn NtSuspendProcess(process_handle: *mut std::ffi::c_void) -> i32;
    fn NtResumeProcess(process_handle: *mut std::ffi::c_void) -> i32;
}

/// Mata el proceso hijo y sus descendientes (p. ej. `ffmpeg` de yt-dlp).
fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        let mut taskkill = Command::new("taskkill");
        silent_command(&mut taskkill);
        let _ = taskkill
            .args(["/F", "/T", "/PID", pid.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
    }
    #[cfg(not(windows))]
    {
        let _ = child.kill();
    }
}

/// Aplica `CREATE_NO_WINDOW` a un `Command` en Windows.
/// En otros sistemas no hace nada.
fn silent_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn silent_command_no_panic() {
        let mut cmd = Command::new("echo");
        silent_command(&mut cmd);
    }

    #[test]
    fn run_silent_echo() {
        let (program, args) = echo_args("hola", "mundo");
        let output = run_silent(program, &args, None).unwrap();
        assert!(output.success);
        assert!(output.stdout.contains("hola"));
        assert!(output.stdout.contains("mundo"));
    }

    #[test]
    fn run_silent_lines_echo() {
        let (program, args) = echo_args("linea1", "linea2");
        let lines = run_silent_lines(program, &args, None).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("linea1"));
        assert!(lines[0].contains("linea2"));
    }

    /// Devuelve el programa y args para `echo` según la plataforma.
    /// Usa literales estáticos para evitar problemas de lifetime.
    fn echo_args(a: &'static str, b: &'static str) -> (&'static str, Vec<&'static str>) {
        #[cfg(windows)]
        {
            ("cmd", vec!["/c", "echo", a, b])
        }
        #[cfg(not(windows))]
        {
            ("echo", vec![a, b])
        }
    }

    #[test]
    fn run_silent_nonexistent_command() {
        let result = run_silent("comando_que_no_existe_xyz", &[], None);
        assert!(result.is_err());
    }

    #[test]
    fn error_classification() {
        use std::io::ErrorKind;
        let permanent = std::io::Error::new(ErrorKind::PermissionDenied, "403 Forbidden");
        assert_eq!(DownloadError::classify(&permanent), ErrorClass::Permanent);

        let retryable = std::io::Error::new(ErrorKind::TimedOut, "timeout");
        assert_eq!(DownloadError::classify(&retryable), ErrorClass::Retryable);

        let unknown = std::io::Error::new(ErrorKind::Other, "algo raro");
        assert_eq!(DownloadError::classify(&unknown), ErrorClass::Unknown);
    }

    #[test]
    fn timeout_variant_exists() {
        // Verifica que la variante Timeout se puede construir y coincidir.
        let err = DownloadError::Timeout {
            tool: "test".to_string(),
            timeout_secs: 5,
        };
        assert!(matches!(err, DownloadError::Timeout { .. }));
        assert_eq!(err.to_string().contains("timeout"), true);
    }

    #[cfg(windows)]
    #[test]
    fn streaming_silent_cancels_process() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&flag);
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            cancel_flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let output = run_streaming_silent(
            "cmd",
            &["/c", "ping", "-n", "10", "127.0.0.1"],
            Some(Duration::from_secs(10)),
            Some(&flag),
            |_| {},
        )
        .unwrap();
        canceller.join().unwrap();
        assert!(output.cancelled);
        assert!(!output.success);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn streaming_silent_pauses_and_resumes_process() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let flag = Arc::new(AtomicBool::new(false));
        let toggle_flag = Arc::clone(&flag);
        let toggler = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            toggle_flag.store(true, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(500));
            toggle_flag.store(false, Ordering::Relaxed);
        });
        let started = Instant::now();
        let output = run_streaming_silent_controlled(
            "cmd",
            &["/c", "ping", "-n", "2", "127.0.0.1"],
            Some(Duration::from_secs(10)),
            None,
            Some(&flag),
            |_| {},
        )
        .unwrap();
        toggler.join().unwrap();
        assert!(output.success);
        assert!(started.elapsed() >= Duration::from_millis(450));
    }

    #[test]
    fn timeout_applies_to_nonexistent_with_timeout() {
        // Un comando inexistente con timeout falla con Process, no Timeout.
        // Esto verifica que el camino de timeout es distinto al de error de proceso.
        let result = run_silent("comando_inexistente_xyz", &[], Some(Duration::from_secs(5)));
        assert!(result.is_err());
        match result.unwrap_err() {
            DownloadError::Process { tool, .. } => {
                assert_eq!(tool, "comando_inexistente_xyz");
            }
            other => panic!("esperaba Process, got {other:?}"),
        }
    }
}
