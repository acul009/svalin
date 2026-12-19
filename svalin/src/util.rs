use std::time::Duration;

pub mod files;
pub mod key_storage;
pub mod location;
pub mod rpc_subscribe;
pub mod smart_subscriber;
// mod test;

/// Attempt zero returns immediately. The first retry waits between half of
/// `initial` and `initial`. Each subsequent retry doubles the upper bound.
pub async fn exponential_backoff(initial: Duration, attempt: u32) {
    if attempt == 0 {
        return;
    }

    let mut max_delay = initial.max(Duration::from_nanos(1));
    for _ in 1..attempt {
        max_delay = max_delay.saturating_mul(2);
        if max_delay == Duration::MAX {
            break;
        }
    }

    let jitter = rand::random_range(Duration::ZERO..=max_delay / 2);
    tokio::time::sleep(max_delay - jitter).await;
}
