//! Slow work that would stall the threads that serve requests: bcrypt and scrypt.

use tokio::{sync::Semaphore, task::spawn_blocking};

/// How many run at once. The blocking pool alone would start hundreds, and each scrypt holds
/// 32 MiB, so one burst of requests could use gigabytes. The rest wait their turn.
static SLOTS: Semaphore = Semaphore::const_new(4);

pub async fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let _slot = SLOTS.acquire().await.map_err(|err| err.to_string())?;
    spawn_blocking(work).await.map_err(|err| err.to_string())
}
