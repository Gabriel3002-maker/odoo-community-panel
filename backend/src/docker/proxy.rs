//! What the proxy and the containers say about use: when an environment last started and which
//! hosts were last asked for, from Traefik's access log.

use super::{odoo_name, Orchestrator};
use bollard::{
    container::{LogOutput, LogsOptions},
    errors::Error,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use std::collections::HashMap;

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.with_timezone(&Utc))
}

/// Notes the host and time of one JSON line of Traefik's access log, keeping the latest per host.
/// Anything else in the log (other formats, partial lines) is ignored.
fn note_request(line: &str, seen: &mut HashMap<String, DateTime<Utc>>) {
    let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let host = entry.get("RequestHost").and_then(|h| h.as_str());
    let at = entry.get("StartUTC").and_then(|t| t.as_str()).and_then(parse_time);
    if let (Some(host), Some(at)) = (host, at) {
        let latest = seen.entry(host.to_lowercase()).or_insert(at);
        *latest = (*latest).max(at);
    }
}

impl Orchestrator {
    /// When a container last started; `None` if it does not exist.
    pub async fn started_at(&self, container: &str) -> Option<DateTime<Utc>> {
        let info = self.docker.inspect_container(container, None).await.ok()?;
        parse_time(&info.state?.started_at?)
    }

    /// When a container last started, only if it is running right now. A stopped proxy logs no
    /// requests, so its silence says nothing about use.
    pub async fn running_since(&self, container: &str) -> Option<DateTime<Utc>> {
        let info = self.docker.inspect_container(container, None).await.ok()?;
        let state = info.state?;
        if state.running != Some(true) {
            return None;
        }
        parse_time(&state.started_at?)
    }

    /// When the Odoo container of an environment last started.
    pub async fn env_started_at(&self, name: &str) -> Option<DateTime<Utc>> {
        self.started_at(&odoo_name(name)).await
    }

    /// The last time each host was requested through the proxy since `since`, read from its access
    /// log (JSON, on stdout).
    pub async fn last_requests(
        &self,
        proxy: &str,
        since: DateTime<Utc>,
    ) -> Result<HashMap<String, DateTime<Utc>>, Error> {
        let mut stream = self.docker.logs(
            proxy,
            Some(LogsOptions::<String> {
                stdout: true,
                stderr: false,
                since: since.timestamp(),
                tail: "all".into(),
                ..Default::default()
            }),
        );
        let mut seen = HashMap::new();
        // A line can arrive split between two chunks.
        let mut pending = String::new();
        while let Some(chunk) = stream.next().await {
            if let LogOutput::StdOut { message } | LogOutput::Console { message } = chunk? {
                pending.push_str(&String::from_utf8_lossy(&message));
                while let Some(end) = pending.find('\n') {
                    let line: String = pending.drain(..=end).collect();
                    note_request(&line, &mut seen);
                }
            }
        }
        note_request(&pending, &mut seen);
        Ok(seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_request_of_each_host_is_kept() {
        let mut seen = HashMap::new();
        for line in [
            r#"{"RequestHost":"Dev.odoo.test","StartUTC":"2026-07-19T10:00:00.5Z","DownstreamStatus":200}"#,
            r#"{"RequestHost":"dev.odoo.test","StartUTC":"2026-07-19T12:30:00Z"}"#,
            r#"{"RequestHost":"dev.odoo.test","StartUTC":"2026-07-19T11:00:00Z"}"#,
            r#"{"RequestHost":"stg.odoo.test","StartUTC":"2026-07-19T09:00:00Z"}"#,
            "no es json",
            r#"{"RequestHost":"x.odoo.test"}"#,
            "",
        ] {
            note_request(line, &mut seen);
        }
        assert_eq!(seen.len(), 2);
        assert_eq!(seen["dev.odoo.test"].to_rfc3339(), "2026-07-19T12:30:00+00:00");
        assert_eq!(seen["stg.odoo.test"].to_rfc3339(), "2026-07-19T09:00:00+00:00");
    }
}
