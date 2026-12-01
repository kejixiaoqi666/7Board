//! 原生服务的配置检查。问题只标记配置项，不持有环境变量的值。
use std::{env, io};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConfigIssue {
    SubscriptionKey,
    PublicUrl,
}

impl ConfigIssue {
    fn requirement(self) -> &'static str {
        match self {
            Self::SubscriptionKey => "SEVENBOARD_SUBSCRIPTION_KEY 必须至少有 32 字节",
            Self::PublicUrl => {
                "SEVENBOARD_PUBLIC_URL 去除首尾空白后必须非空且以 http:// 或 https:// 开头"
            }
        }
    }
}

pub(super) fn valid_key(key: &str) -> bool {
    key.len() >= 32
}

fn config_issues(key: Option<&str>, public_url: Option<&str>) -> Vec<ConfigIssue> {
    let mut issues = Vec::new();
    if !key.is_some_and(valid_key) {
        issues.push(ConfigIssue::SubscriptionKey);
    }
    let base = public_url.unwrap_or_default().trim();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        issues.push(ConfigIssue::PublicUrl);
    }
    issues
}

pub(super) fn current_issues() -> Vec<ConfigIssue> {
    let key = env::var("SEVENBOARD_SUBSCRIPTION_KEY").ok();
    let base = env::var("SEVENBOARD_PUBLIC_URL").ok();
    config_issues(key.as_deref(), base.as_deref())
}

pub(super) fn check_startup() -> io::Result<()> {
    let issues = current_issues();
    if issues.is_empty() {
        return Ok(());
    }
    let message = issues
        .into_iter()
        .map(ConfigIssue::requirement)
        .collect::<Vec<_>>()
        .join("；");
    if matches!(
        env::var("SEVENBOARD_ALLOW_INCOMPLETE_CONFIG").as_deref(),
        Ok("true")
    ) {
        eprintln!("警告：{message}；已按 SEVENBOARD_ALLOW_INCOMPLETE_CONFIG=true 继续启动");
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, message))
    }
}

#[cfg(test)]
mod tests {
    use super::{ConfigIssue::*, config_issues};

    #[test]
    fn native_config_issues_cover_required_settings() {
        let key = "x".repeat(32);
        let short = "x".repeat(31);
        let multibyte = "界".repeat(10) + "ab";
        let valid = Some(key.as_str());
        let url = Some("https://example.test");
        assert!(config_issues(valid, url).is_empty());
        assert!(config_issues(Some(&multibyte), Some("  http://example.test/\n")).is_empty());
        assert_eq!(config_issues(None, url), vec![SubscriptionKey]);
        assert_eq!(config_issues(Some(&short), url), vec![SubscriptionKey]);
        assert_eq!(config_issues(valid, None), vec![PublicUrl]);
        assert_eq!(config_issues(valid, Some("example.test")), vec![PublicUrl]);
        assert_eq!(config_issues(valid, Some(" \t\n")), vec![PublicUrl]);
        assert_eq!(config_issues(None, None), vec![SubscriptionKey, PublicUrl]);
    }
}
