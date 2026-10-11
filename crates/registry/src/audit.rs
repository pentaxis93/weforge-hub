//! The registry's audit line: one compact JSON line for every add or remove
//! request, with the same members in the same order whichever path it came
//! through, so one journal query finds every request.

use serde::Serialize;

/// The path a request came through: the program's `add` and `remove`
/// commands, or the HTTP interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    Cli,
    Http,
}

/// One request's audit record.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub via: Via,
    pub action: &'a str,
    pub rid: Option<&'a str>,
    pub signer_nid: Option<&'a str>,
    pub ok: bool,
    pub error_code: Option<&'a str>,
    pub client: Option<&'a str>,
    pub user_agent: Option<&'a str>,
}

#[derive(Serialize)]
struct Line<'a> {
    event: &'static str,
    via: Via,
    action: &'a str,
    rid: Option<&'a str>,
    signer_nid: Option<&'a str>,
    ok: bool,
    error_code: Option<&'a str>,
    client: Option<&'a str>,
    user_agent: Option<&'a str>,
}

impl Request<'_> {
    /// The compact JSON line, without a trailing newline.
    #[must_use]
    pub fn line(&self) -> String {
        serde_json::to_string(&Line {
            event: "registry-request",
            via: self.via,
            action: self.action,
            rid: self.rid,
            signer_nid: self.signer_nid,
            ok: self.ok,
            error_code: self.error_code,
            client: self.client,
            user_agent: self.user_agent,
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{Request, Via};

    #[test]
    fn both_paths_write_the_same_members_in_the_same_order() {
        let request = |via| Request {
            via,
            action: "add",
            rid: Some("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"),
            signer_nid: None,
            ok: false,
            error_code: Some("bad-signature"),
            client: None,
            user_agent: None,
        };
        let expected = |via: &str| {
            format!(
                "{{\"event\":\"registry-request\",\"via\":\"{via}\",\"action\":\"add\",\"rid\":\"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c\",\"signer_nid\":null,\"ok\":false,\"error_code\":\"bad-signature\",\"client\":null,\"user_agent\":null}}"
            )
        };
        assert_eq!(request(Via::Cli).line(), expected("cli"));
        assert_eq!(request(Via::Http).line(), expected("http"));
    }
}
