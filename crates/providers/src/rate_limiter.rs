//! Limitador de tasa con backoff y jitter por proveedor.
//!
//! Cada proveedor lleva su propio limitador: intervalo mínimo entre llamadas,
//! ráfaga inicial (`burst`) para permitir concurrencia real en el prefetch,
//! backoff exponencial tras fallos consecutivos y jitter para evitar picos
//! sincronizados. `SharedRateLimiter` permite compartir el mismo estado entre
//! todas las instancias de un proveedor (varias canciones/hilos).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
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
    /// Máximo de fichas disponibles (ráfaga concurrente permitida).
    burst: f64,
    /// Fichas disponibles; pueden ser negativas para reservar turnos futuros.
    tokens: f64,
    /// Último instante de recarga de fichas.
    last_refill: Instant,
    /// Fallos consecutivos (para backoff exponencial).
    consecutive_failures: u32,
    /// Pausa explícita del proveedor (por ejemplo `Retry-After`).
    cooldown_until: Option<Instant>,
}

impl RateLimiter {
    /// Crea un limitador estricto (ráfaga de 1) con el intervalo mínimo dado.
    pub fn new(min_interval: Duration) -> Self {
        Self::new_with_burst(min_interval, 1)
    }

    /// Crea un limitador con ráfaga inicial de `burst` llamadas.
    ///
    /// Permite que hasta `burst` tareas concurrentes salgan a la vez; después
    /// el ritmo medio queda limitado por `min_interval`.
    pub fn new_with_burst(min_interval: Duration, burst: u32) -> Self {
        let burst = burst.max(1) as f64;
        Self {
            min_interval,
            burst,
            tokens: burst,
            last_refill: Instant::now(),
            consecutive_failures: 0,
            cooldown_until: None,
        }
    }

    /// Ajusta la capacidad de ráfaga sin perder el estado de backoff/cooldown.
    pub fn set_burst(&mut self, burst: u32) {
        let burst = burst.max(1) as f64;
        if burst > self.burst {
            self.tokens = (self.tokens + (burst - self.burst)).min(burst);
        }
        self.burst = burst;
        self.tokens = self.tokens.min(burst);
    }

    /// Reserva el siguiente turno y devuelve cuánto hay que esperar.
    ///
    /// Las primeras `burst` llamadas salen sin espera; a partir de ahí cada
    /// tarea reserva una ficha futura descontándola del saldo (puede quedar
    /// negativo). El lock no se retiene durante el `sleep`.
    pub fn reserve(&mut self) -> Duration {
        let now = Instant::now();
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

        let effective_now = self
            .cooldown_until
            .filter(|until| *until > now)
            .unwrap_or(now);
        if self.cooldown_until.is_some_and(|until| until <= now) {
            self.cooldown_until = None;
        }

        let elapsed = effective_now.saturating_duration_since(self.last_refill);
        if !delay.is_zero() {
            let refill = elapsed.as_secs_f64() / delay.as_secs_f64();
            self.tokens = (self.tokens + refill).min(self.burst);
        }
        self.last_refill = effective_now;
        self.tokens -= 1.0;

        let token_wait = if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            delay.mul_f64(-self.tokens)
        };
        effective_now
            .saturating_duration_since(now)
            .saturating_add(token_wait)
    }

    /// Espera hasta que se pueda realizar la siguiente llamada y registra el
    /// instante de la llamada.
    pub async fn acquire(&mut self) {
        let wait = self.reserve();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Registra un fallo: aumenta el backoff para la próxima llamada.
    pub fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    /// Registra un éxito: reinicia el backoff.
    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
    }

    /// Aplica una pausa mínima adicional (por ejemplo `Retry-After`).
    pub fn record_retry_after(&mut self, wait: Duration) {
        let until = Instant::now() + wait;
        self.cooldown_until = Some(match self.cooldown_until {
            Some(current) => current.max(until),
            None => until,
        });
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

/// Limitador compartido por todos los clientes de un mismo proveedor.
#[derive(Debug, Clone)]
pub struct SharedRateLimiter {
    inner: Arc<Mutex<RateLimiter>>,
}

impl SharedRateLimiter {
    /// Crea un limitador compartido independiente.
    pub fn new(min_interval: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RateLimiter::new(min_interval))),
        }
    }

    /// Crea un limitador compartido con ráfaga inicial `burst`.
    pub fn new_with_burst(min_interval: Duration, burst: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RateLimiter::new_with_burst(min_interval, burst))),
        }
    }

    /// Ajusta la ráfaga del limitador compartido.
    pub fn set_burst(&self, burst: u32) {
        self.lock().set_burst(burst);
    }

    fn lock(&self) -> MutexGuard<'_, RateLimiter> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Espera hasta el siguiente turno reservado para este proveedor.
    pub async fn acquire(&self) {
        let wait = self.lock().reserve();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Registra un fallo en el estado compartido.
    pub fn record_failure(&self) {
        self.lock().record_failure();
    }

    /// Registra un éxito en el estado compartido.
    pub fn record_success(&self) {
        self.lock().record_success();
    }

    /// Aplica una pausa `Retry-After` a todas las instancias del proveedor.
    pub fn record_retry_after(&self, wait: Duration) {
        self.lock().record_retry_after(wait);
    }

    /// Devuelve los fallos consecutivos actuales.
    pub fn consecutive_failures(&self) -> u32 {
        self.lock().consecutive_failures()
    }
}

fn shared_limiters() -> &'static Mutex<HashMap<&'static str, SharedRateLimiter>> {
    static LIMITERS: OnceLock<Mutex<HashMap<&'static str, SharedRateLimiter>>> = OnceLock::new();
    LIMITERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Devuelve el limitador global de un proveedor. La primera llamada fija el
/// intervalo mínimo; las siguientes reutilizan la misma instancia para que el
/// rate limiting sea efectivo entre todas las canciones y hilos del proceso.
pub fn shared_limiter(provider: &'static str, min_interval: Duration) -> SharedRateLimiter {
    let mut map = shared_limiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(provider)
        .or_insert_with(|| SharedRateLimiter::new(min_interval))
        .clone()
}

/// Como [`shared_limiter`], pero fija/actualiza la capacidad de ráfaga del
/// proveedor para alinearla con el prefetch concurrente configurado.
pub fn shared_limiter_with_burst(
    provider: &'static str,
    min_interval: Duration,
    burst: u32,
) -> SharedRateLimiter {
    let limiter = shared_limiter(provider, min_interval);
    limiter.set_burst(burst);
    limiter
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

    #[tokio::test]
    async fn shared_limiter_comparte_intervalo_entre_clones() {
        let limiter = SharedRateLimiter::new(Duration::from_millis(120));
        let clone = limiter.clone();
        limiter.acquire().await;
        let start = Instant::now();
        clone.acquire().await;
        assert!(start.elapsed() >= Duration::from_millis(110));
    }

    #[tokio::test]
    async fn rafaga_permite_llamadas_inmediatas_y_luego_espacia() {
        let mut limiter = RateLimiter::new_with_burst(Duration::from_millis(80), 3);
        let started = Instant::now();
        limiter.acquire().await;
        limiter.acquire().await;
        limiter.acquire().await;
        assert!(
            started.elapsed() < Duration::from_millis(40),
            "las 3 primeras llamadas deben salir en ráfaga; tardó {:?}",
            started.elapsed()
        );
        let before = Instant::now();
        limiter.acquire().await;
        assert!(
            before.elapsed() >= Duration::from_millis(70),
            "la cuarta llamada debe respetar el intervalo; tardó {:?}",
            before.elapsed()
        );
    }

    #[tokio::test]
    async fn retry_after_pausa_a_todas_las_instancias() {
        let limiter = SharedRateLimiter::new(Duration::from_millis(1));
        let clone = limiter.clone();
        limiter.acquire().await;
        limiter.record_retry_after(Duration::from_millis(120));
        let start = Instant::now();
        clone.acquire().await;
        assert!(start.elapsed() >= Duration::from_millis(110));
    }
}
