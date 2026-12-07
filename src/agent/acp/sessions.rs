//! The `session/list` side of ACP: the sidebar's source when the selected
//! agent is an ACP service.
//!
//! The list is read-only. Each call starts the configured agent, initializes,
//! asks for the sessions of one project, and stops and reaps the child again;
//! callers run it on a background thread.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::sessions::SessionKey;

use super::client::{ConnectionProfile, InitializeResult, initialize_params};
use super::transport::Transport;

/// How long one `session/list` call may take, from spawn to finish.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// How many pages of results are read before the list is trusted as complete.
const MAX_PAGES: usize = 10;

/// One session the agent knows, as far as the sidebar needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSessionSummary {
    /// The configured service name, part of the session key.
    pub agent: String,
    pub id: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
    pub updated_at: Option<SystemTime>,
    pub message_count: Option<u64>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
}

impl AcpSessionSummary {
    pub fn key(&self) -> SessionKey {
        SessionKey::acp(&self.agent, &self.id)
    }

    /// The title the sidebar shows; a session without one is named by its id.
    pub fn display_title(&self) -> String {
        let title = self.title.trim();
        if !title.is_empty() {
            return title.to_string();
        }
        let short: String = self.id.chars().take(8).collect();
        format!("Session {short}")
    }

    /// Message count and provider/model, when the agent reported them.
    pub fn meta_label(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(count) = self.message_count {
            parts.push(match count {
                1 => "1 message".to_string(),
                count => format!("{count} messages"),
            });
        }
        let model = match (&self.provider_id, &self.model_id) {
            (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
            (Some(provider), None) => Some(provider.clone()),
            (None, Some(model)) => Some(model.clone()),
            (None, None) => None,
        };
        parts.extend(model);
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// Lists the sessions of `profile`'s working directory. The child is always
/// stopped, including on errors, so a failed list leaks nothing.
pub fn list_sessions(
    profile: &ConnectionProfile,
    agent: &str,
    limit: usize,
) -> Result<Vec<AcpSessionSummary>, String> {
    let mut command = profile
        .command()
        .map_err(|error| format!("could not start `{}`: {error}", profile.label()))?;
    let transport = Transport::spawn(&mut command)
        .map_err(|error| format!("could not start `{}`: {error}", profile.label()))?;
    let mut transport = transport;
    let cancelled = AtomicBool::new(false);
    let result = list_over(&mut transport, profile, agent, limit, &cancelled);
    let stderr_tail = transport.finish();
    result.map_err(|error| {
        let stderr_tail = stderr_tail.trim();
        if stderr_tail.is_empty() || error.contains(stderr_tail) {
            error
        } else {
            format!("{error}\n{stderr_tail}")
        }
    })
}

fn list_over(
    transport: &mut Transport,
    profile: &ConnectionProfile,
    agent: &str,
    limit: usize,
    cancelled: &AtomicBool,
) -> Result<Vec<AcpSessionSummary>, String> {
    let initialized = transport
        .request("initialize", initialize_params(), LIST_TIMEOUT, cancelled)
        .map_err(|error| format!("{agent} could not initialize: {error}"))?;
    let capabilities = InitializeResult::parse(&initialized)
        .map_err(|error| format!("{agent} sent an invalid initialize result: {error}"))?;
    if !capabilities.session_capabilities.list {
        return Err(format!("{agent} cannot list sessions"));
    }
    let mut sessions = Vec::new();
    let mut cursor: Option<String> = None;
    // The agent stores canonical paths (`/private/tmp` on macOS); ask for the
    // project under the same name it knows.
    let project = profile
        .cwd
        .as_ref()
        .map(|cwd| cwd.canonicalize().unwrap_or_else(|_| cwd.clone()));
    for _ in 0..MAX_PAGES {
        let mut params = json!({});
        if let Some(cwd) = &project {
            params["cwd"] = json!(cwd.to_string_lossy());
        }
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let page = transport
            .request("session/list", params, LIST_TIMEOUT, cancelled)
            .map_err(|error| format!("{agent} could not list sessions: {error}"))?;
        let (mut summary, next) = parse_session_list(&page, agent)?;
        sessions.append(&mut summary);
        match next.filter(|next| !next.is_empty() && sessions.len() < limit) {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    if let Some(project) = &project {
        sessions.retain(|session| {
            session.cwd.as_ref().is_none_or(|session_cwd| {
                &session_cwd
                    .canonicalize()
                    .unwrap_or_else(|_| session_cwd.clone())
                    == project
            })
        });
    }
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    sessions.truncate(limit);
    Ok(sessions)
}

/// Parses one `session/list` result: the sessions and the cursor for the next
/// page, when the agent paginates.
pub fn parse_session_list(
    result: &Value,
    agent: &str,
) -> Result<(Vec<AcpSessionSummary>, Option<String>), String> {
    let entries = result["sessions"]
        .as_array()
        .ok_or_else(|| "the session list has no sessions array".to_string())?;
    let mut sessions = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(id) = entry["sessionId"].as_str().filter(|id| !id.is_empty()) else {
            eprintln!("pi-gpui: ACP: skipping a listed session without an id");
            continue;
        };
        let meta = &entry["_meta"];
        sessions.push(AcpSessionSummary {
            agent: agent.to_string(),
            id: id.to_string(),
            title: entry["title"].as_str().unwrap_or_default().to_string(),
            cwd: entry["cwd"].as_str().map(PathBuf::from),
            updated_at: parse_updated_at(&entry["updatedAt"]),
            message_count: meta["messageCount"].as_u64(),
            provider_id: meta["providerId"].as_str().map(str::to_string),
            model_id: meta["modelId"].as_str().map(str::to_string),
        });
    }
    let next = result["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_string);
    Ok((sessions, next))
}

fn parse_updated_at(value: &Value) -> Option<SystemTime> {
    match value {
        Value::String(text) => parse_rfc3339(text),
        Value::Number(number) => number
            .as_u64()
            .map(|millis| UNIX_EPOCH + Duration::from_millis(millis)),
        _ => None,
    }
}

/// RFC 3339 as ACP agents write `updatedAt`, e.g. `2026-12-07T12:34:56.789Z`
/// or `2026-12-07T12:34:56+01:00`. A missing offset is read as UTC.
fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', 't'])?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, offset_seconds) = split_offset(rest)?;
    let mut clock_parts = clock.split(':');
    let hour: u32 = clock_parts.next()?.parse().ok()?;
    let minute: u32 = clock_parts.next()?.parse().ok()?;
    let seconds = clock_parts.next()?;
    let (second, fraction) = match seconds.split_once('.') {
        Some((second, fraction)) => (second, Some(fraction)),
        None => (seconds, None),
    };
    let second: u32 = second.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let nanos = fraction
        .map(|fraction| {
            let digits: String = fraction.chars().take(9).collect();
            let padded = format!("{digits:0<9}");
            padded.parse::<u32>().ok()
        })
        .unwrap_or(Some(0))?;
    let timestamp = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3_600
        + i64::from(minute) * 60
        + i64::from(second)
        - offset_seconds;
    let instant = if timestamp >= 0 {
        UNIX_EPOCH + Duration::new(timestamp.unsigned_abs(), nanos)
    } else {
        UNIX_EPOCH - Duration::new(timestamp.unsigned_abs(), nanos)
    };
    Some(instant)
}

/// Splits the clock from `Z` or `+HH:MM`/`-HH:MM` and returns the offset east
/// of UTC in seconds.
fn split_offset(clock: &str) -> Option<(&str, i64)> {
    if let Some(clock) = clock.strip_suffix('Z').or_else(|| clock.strip_suffix('z')) {
        return Some((clock, 0));
    }
    for (index, character) in clock.char_indices().rev() {
        if character == '+' || character == '-' {
            let offset = &clock[index + 1..];
            let (hours, minutes) = offset.split_once(':')?;
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let sign = if character == '-' { -1 } else { 1 };
            return Some((&clock[..index], sign * (hours * 3_600 + minutes * 60)));
        }
    }
    Some((clock, 0))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// civil calendar algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOSE_LIST: &str = r#"{
        "sessions": [
            {
                "sessionId": "20261207_1",
                "cwd": "/Users/me/project",
                "title": "Fix the sidebar",
                "updatedAt": "2026-12-07T12:34:56.789Z",
                "_meta": {
                    "messageCount": 12,
                    "createdAt": "2026-12-06T09:00:00Z",
                    "providerId": "anthropic",
                    "modelId": "claude-sonnet-4"
                }
            },
            {
                "sessionId": "20261207_2",
                "cwd": "/Users/me/project",
                "updatedAt": "2026-12-07T13:00:00+01:00"
            }
        ],
        "nextCursor": "page-2"
    }"#;

    #[test]
    fn the_list_keeps_title_age_and_metadata() {
        let result: Value = serde_json::from_str(GOOSE_LIST).unwrap();
        let (sessions, cursor) = parse_session_list(&result, "goose").unwrap();
        assert_eq!(cursor.as_deref(), Some("page-2"));
        assert_eq!(sessions.len(), 2);
        let first = &sessions[0];
        assert_eq!(first.agent, "goose");
        assert_eq!(first.key(), SessionKey::acp("goose", "20261207_1"));
        assert_eq!(first.display_title(), "Fix the sidebar");
        assert_eq!(
            first.meta_label().as_deref(),
            Some("12 messages · anthropic/claude-sonnet-4")
        );
        assert_eq!(
            first.updated_at.unwrap(),
            UNIX_EPOCH + Duration::from_millis(1_796_646_896_789)
        );
        let second = &sessions[1];
        assert_eq!(second.display_title(), "Session 20261207");
        assert_eq!(second.updated_at, parse_rfc3339("2026-12-07T12:00:00Z"));
        assert_eq!(second.meta_label(), None);
    }

    #[test]
    fn rfc3339_offsets_and_fractions_are_understood() {
        let utc = parse_rfc3339("2026-12-07T12:00:00Z").unwrap();
        assert_eq!(parse_rfc3339("2026-12-07T13:00:00+01:00"), Some(utc));
        assert_eq!(parse_rfc3339("2026-12-07T07:00:00-05:00"), Some(utc));
        assert_eq!(
            parse_rfc3339("2026-12-07T12:00:00.250Z").unwrap(),
            utc + Duration::from_millis(250)
        );
        assert_eq!(parse_rfc3339("not a date"), None);
        assert_eq!(parse_rfc3339("2026-13-07T12:00:00Z"), None);
    }

    #[test]
    fn a_list_without_sessions_is_an_error() {
        assert!(parse_session_list(&json!({}), "goose").is_err());
    }

    #[test]
    fn a_list_entry_without_an_id_is_skipped() {
        let (sessions, cursor) =
            parse_session_list(&json!({ "sessions": [{ "title": "x" }] }), "goose").unwrap();
        assert!(sessions.is_empty());
        assert_eq!(cursor, None);
    }

    /// Run with `cargo test live_goose_lists -- --ignored --nocapture`. It
    /// only lists; no session is opened and nothing is written to goose.
    #[test]
    #[ignore = "starts the real goose agent"]
    fn live_goose_lists_sessions() {
        let profile = ConnectionProfile {
            command: "goose".to_string(),
            args: vec!["acp".to_string()],
            env: Vec::new(),
            cwd: std::env::var_os("PI_GPUI_LIVE_CWD").map(PathBuf::from),
        };
        let sessions = list_sessions(&profile, "goose", 10).expect("goose lists its sessions");
        println!("goose sessions: {}", sessions.len());
        for session in &sessions {
            println!(
                "  {} | {} | {:?} | {:?} | {:?}",
                session.id,
                session.display_title(),
                session.updated_at,
                session.meta_label(),
                session.cwd
            );
        }
        assert!(!sessions.is_empty(), "this machine has goose sessions");
    }
}
