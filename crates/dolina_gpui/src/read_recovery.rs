//! Retry policy for host-authorized, read-only service queries. Only explicit
//! failure categories participate. Never infer retry safety from display text.
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadFailure {
    Network,
    Database,
    Busy,
    Other(String),
}

impl From<String> for ReadFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for ReadFailure {
    fn from(message: &str) -> Self {
        Self::Other(message.to_owned())
    }
}

impl ReadFailure {
    pub fn message(&self) -> &str {
        match self {
            Self::Network => "暂时无法连接服务",
            Self::Database => "暂时无法连接团队数据库",
            Self::Busy => "服务繁忙",
            Self::Other(text) => text,
        }
    }

    pub fn transient(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

/// One instance per logical read. Discard on success, navigation or explicit
/// refresh. A visible page may keep polling, one request at a time, at 30s.
#[derive(Default)]
pub struct ReadBackoff(u8);

impl ReadBackoff {
    pub fn next_delay(&mut self, error: &ReadFailure) -> Option<Duration> {
        if !error.transient() {
            return None;
        }
        let seconds = (1_u64 << self.0).min(30);
        self.0 = (self.0 + 1).min(5);
        Some(Duration::from_secs(seconds))
    }
}

/// Re-read one projection while its owner and request are current. The callback
/// receives Some on a transient failure and None just before the next attempt.
/// It must reject a closed/superseded view. A cancelled read has no result.
/// Only the host's read endpoint is reachable here, never Tools::call.
pub async fn read_while_open(
    cx: &mut gpui_kit::AsyncWindowContext,
    backend: &std::sync::Arc<dyn crate::surface::Tools>,
    tool: &str,
    args: &serde_json::Value,
    mut current: impl FnMut(&mut gpui_kit::AsyncWindowContext, Option<&ReadFailure>) -> bool,
) -> Option<Result<serde_json::Value, String>> {
    use gpui_kit::AppContext as _;
    let mut policy = ReadBackoff::default();
    loop {
        let (service, name, input) = (backend.clone(), tool.to_owned(), args.clone());
        let error = match cx
            .background_spawn(async move { service.read_once(&name, &input) })
            .await
        {
            Ok(data) => return Some(Ok(data)),
            Err(error) => error,
        };
        let Some(delay) = policy.next_delay(&error) else {
            return Some(Err(error.message().to_owned()));
        };
        if !current(cx, Some(&error)) {
            return None;
        }
        cx.background_executor().timer(delay).await;
        if !current(cx, None) {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_typed_outages_retry_and_delays_saturate() {
        let mut policy = ReadBackoff::default();
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            assert_eq!(
                policy.next_delay(&ReadFailure::Network),
                Some(Duration::from_secs(seconds))
            );
        }
        assert_eq!(policy.next_delay(&ReadFailure::from("EHOSTUNREACH")), None);
        assert_eq!(
            ReadBackoff::default().next_delay(&ReadFailure::Busy),
            Some(Duration::from_secs(1))
        );
    }
}
