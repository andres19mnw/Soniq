//! Runner de procesos externos silenciosos (`CREATE_NO_WINDOW` en Windows).

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::error::{DownloadError, ErrorClass};

const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Resultado de la ejecución de un proceso externo.
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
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
    let mut cmd = Command::new(program);
    silent_command(&mut cmd);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = cmd.spawn().map_err(|e| {
        DownloadError::Process {
            tool: program.to_string(),
            message: e.to_string(),
        }
    })?;

    let output = match timeout {
        Some(duration) => {
            // Ejecutar wait_with_output en un hilo separado con timeout.
            let (tx, rx) = mpsc::channel();
            let handle = thread::spawn(move || {
                let result = child.wait_with_output();
                let _ = tx.send(result);
            });

            match rx.recv_timeout(duration) {
                Ok(result) => {
                    let _ = handle.join();
                    result.map_err(|e| DownloadError::Process {
                        tool: program.to_string(),
                        message: e.to_string(),
                    })?
                }
                Err(_) => {
                    // El child se movió al hilo y no puede matarse directamente.
                    // El proceso huérfano se limpia al salir del programa.
                    let _ = handle.join();
                    return Err(DownloadError::Timeout {
                        tool: program.to_string(),
                        timeout_secs: duration.as_secs(),
                    });
                }
            }
        }
        None => child.wait_with_output().map_err(|e| DownloadError::Process {
            tool: program.to_string(),
            message: e.to_string(),
        })?,
    };

    Ok(ProcessOutput {
        status_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        success: output.status.success(),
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
        assert_eq!(
            DownloadError::classify(&permanent),
            ErrorClass::Permanent
        );

        let retryable = std::io::Error::new(ErrorKind::TimedOut, "timeout");
        assert_eq!(
            DownloadError::classify(&retryable),
            ErrorClass::Retryable
        );

        let unknown = std::io::Error::new(ErrorKind::Other, "algo raro");
        assert_eq!(
            DownloadError::classify(&unknown),
            ErrorClass::Unknown
        );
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
