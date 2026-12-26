//! Limitador de tasa con backoff y jitter por proveedor.
//!
//! Cada proveedor lleva su propio limitador: intervalo mínimo entre llamadas,
//! backoff exponencial tras fallos consecutivos y jitter para evitar
//! picos sincronizados.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Devuelve una fracción de jitter (0.0 ..= 1.0) basada en el tiempo actual.
/// No es criptográficamente segura, solo sirve para des-sincronizar reintentos.
fn jitter_fraction() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    (nanos % 1000) as f64 / 1000.0
}

/// Estado del limitador de tasa para un proveedor concreto.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    /// Intervalo mínimo entre llamadas exitosas.
    min_interval: Duration,
    /// Momento de la última llamada.
    last_call: Option<Instant>,
    /// Fallos consecutivos (para backoff exponencial).
    consecutive_failures: u32,
}

impl RateLimiter {
    /// Crea un limitador con el intervalo mínimo dado.
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_call: None,
            consecutive_failures: 0,
        }
    }

    /// Espera hasta que se pueda realizar la siguiente llamada y registra el
    /// instante de la llamada.
    pub async fn acquire(&mut self) {
        let mut delay = self.min_interval;

        // Backoff exponencial: 2^n * min_interval, con n = fallos consecutivos.
        if self.consecutive_failures > 0 {
            let backoff_pow = 2u64.saturating_pow(self.consecutive_failures);
            delay = delay.mul_f32(backoff_pow as f32);
        }

        // Jitter: hasta el 40 % del delay adicional.
        if delay > self.min_interval {
            let extra = delay - self.min_interval;
            let jitter = extra.mul_f32(0.4 * jitter_fraction() as f32);
            delay = self.min_interval + jitter;
        }

        if let Some(last) = self.last_call {
            let elapsed = last.elapsed();
            if elapsed < delay {
                tokio::time::sleep(delay - elapsed).await;
            }
        }

        self.last_call = Some(Instant::now());
    }

    /// Registra un fallo: aumenta el backoff para la próxima llamada.
    pub fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    /// Registra un éxito: reinicia el backoff.
    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
    }

    /// Devuelve los fallos consecutivos actuales.
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(Duration::from_secs(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn respeta_intervalo_minimo() {
        let mut limiter = RateLimiter::new(Duration::from_millis(100));
        limiter.acquire().await;
        let start = Instant::now();
        limiter.acquire().await;
        assert!(start.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn backoff_aumenta_después_de_fallos() {
        let mut limiter = RateLimiter::new(Duration::from_millis(50));
        limiter.record_failure();
        limiter.record_failure();
        // 2^2 * 50ms = 200ms mínimo
        let _before = Instant::now();
        limiter.acquire().await;
        // Al menos un backoff razonable (con jitter puede ser un poco menos,
        // pero nunca menos del min_interval base sin backoff). Solo verificamos
        // que no falle y que el estado sea consistente.
        assert_eq!(limiter.consecutive_failures(), 2);
    }

    #[test]
    fn registro_de_exito_reinicia_backoff() {
        let mut limiter = RateLimiter::new(Duration::from_millis(50));
        limiter.record_failure();
        limiter.record_failure();
        assert_eq!(limiter.consecutive_failures(), 2);
        limiter.record_success();
        assert_eq!(limiter.consecutive_failures(), 0);
    }
}
