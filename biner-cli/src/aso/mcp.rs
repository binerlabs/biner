//! OpenASO 0.7.0 uses stateless HTTP, JSON responses and one JSON-encoded text
//! part per tool result (src/main/mcp/{server,common,read-tools,write-tools}.ts).
use crate::{
    doctor,
    operation::{self, Deadline, Failed, Outcome},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Write, path::Path, process::Command, time::Duration};

pub(super) const VERSION: &str = "0.7.0";
const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Tool {
    Explore,
    Ranking,
    App,
    Apps,
    Tracked,
    Add,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Self::Explore => "explore_keywords",
            Self::Ranking => "get_keyword_ranking",
            Self::App => "get_app",
            Self::Apps => "list_apps",
            Self::Tracked => "get_app_keywords",
            Self::Add => "add_keywords",
        }
    }

    // Pin the input validation and hints observed in 0.7.0 tools/list. Ignore
    // descriptions, not type, required fields, constraints, defaults or hints.
    fn compatible(self, tool: &mut Value) -> bool {
        let annotations = match self {
            Self::Explore | Self::Ranking | Self::App => {
                json!({"readOnlyHint":true,"openWorldHint":true})
            }
            Self::Apps | Self::Tracked => json!({"readOnlyHint":true,"openWorldHint":false}),
            Self::Add => {
                json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true})
            }
        };
        if tool["annotations"] != annotations {
            return false;
        }
        let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut) else {
            return false;
        };
        schema.remove("$schema");
        let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
            return false;
        };
        for field in fields.values_mut().filter_map(Value::as_object_mut) {
            field.remove("description");
        }
        let term = json!({"type":"string","minLength":1,"maxLength":100});
        let app = json!({"type":"string","minLength":1});
        let country = json!({"type":"string"});
        let mut expected = match self {
            Self::Apps => json!({"properties":{}}),
            Self::App => json!({"required":["app"],"properties":{"app":app,"country":country}}),
            Self::Tracked => json!({"required":["app"],"properties":{
                "app":app,"country":country,
                "scope":{"type":"string","enum":["tracked","ranked"],"default":"tracked"},
                "window":{"type":"string","enum":["1d","7d","30d"],"default":"7d"},
                "includeHistory":{"type":"boolean","default":false},
                "limit":{"type":"integer","minimum":1,"maximum":1000,"default":200}}}),
            Self::Explore => json!({"required":["terms"],"properties":{
                "app":app,"country":country,"refresh":{"type":"boolean","default":false},
                "terms":{"type":"array","items":term,"minItems":1,"maxItems":50}}}),
            Self::Ranking => json!({"required":["term"],"properties":{
                "term":term,"country":country,
                "limit":{"type":"integer","minimum":1,"maximum":250,"default":25}}}),
            Self::Add => json!({"required":["app","terms"],"properties":{
                "app":app,"country":country,
                "terms":{"type":"array","items":term,"minItems":1,"maxItems":100}}}),
        };
        expected["type"] = json!("object");
        tool["inputSchema"] == expected
    }

    fn unsupported(self) -> Failed {
        Failed::blocked(
            "unsupported_capability",
            format!(
                "Verify OpenASO {VERSION} {} is available with its expected input schema and safety hints.",
                self.name()
            ),
        )
    }
}

pub(super) fn invalid() -> Failed {
    Failed::new(
        "openaso_response",
        "OpenASO returned incomplete, mismatched or malformed evidence. Verify the local MCP endpoint and retry the read.",
    )
}

pub(super) struct Client {
    url: String,
    temp: tempfile::TempDir,
    deadline: Deadline,
    id: u32,
    supported: Vec<Tool>,
}

impl Client {
    pub(super) fn connect(port: u16, dir: &Path, deadline: Deadline) -> Outcome<Self> {
        let _phase = crate::profile::phase("aso.mcp_discovery");
        let mut client = Self {
            url: format!("http://127.0.0.1:{port}/mcp"),
            temp: tempfile::tempdir_in(dir)?,
            deadline,
            id: 1,
            supported: Vec::new(),
        };
        let init = client.post(doctor::OPENASO_INIT.as_bytes(), false, false)?;
        if doctor::openaso_version(&init) != Some(VERSION) {
            return Err(Failed::blocked(
                "unsupported_capability",
                "Enable the OpenASO 0.7.0 MCP server (protocol 2025-06-18) in Settings.",
            ));
        }
        client.post(
            br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            true,
            false,
        )?;
        let mut cursors = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut params = json!({});
        for _ in 0..8 {
            let mut page = client.request("tools/list", params, false)?;
            let tools = page["tools"].as_array_mut().ok_or_else(invalid)?;
            for tool in tools {
                let name = tool["name"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 128)
                    .ok_or_else(invalid)?;
                if !names.insert(name.to_owned()) || names.len() > 128 {
                    return Err(invalid());
                }
                if let Some(t) = [
                    Tool::Explore,
                    Tool::Ranking,
                    Tool::App,
                    Tool::Apps,
                    Tool::Tracked,
                    Tool::Add,
                ]
                .into_iter()
                .find(|t| t.name() == name)
                    && t.compatible(tool)
                {
                    client.supported.push(t);
                }
            }
            let Some(next) = page.get("nextCursor") else {
                return Ok(client);
            };
            let cursor = next
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 1024)
                .ok_or_else(invalid)?;
            if !cursors.insert(cursor.to_owned()) {
                return Err(invalid());
            }
            params = json!({"cursor":cursor});
        }
        Err(invalid())
    }

    pub(super) fn require(&self, tool: Tool) -> Outcome {
        if self.supported.contains(&tool) {
            Ok(())
        } else {
            Err(tool.unsupported())
        }
    }

    pub(super) fn call(&mut self, tool: Tool, args: Value) -> Outcome<Value> {
        self.require(tool)?;
        let result = self.request(
            "tools/call",
            json!({"name":tool.name(),"arguments":args}),
            tool == Tool::Add,
        )?;
        match result.get("isError") {
            None | Some(Value::Bool(false)) => (),
            Some(Value::Bool(true)) => {
                return Err(Failed::blocked(
                    "openaso_tool",
                    format!(
                        "OpenASO rejected {}. Check target, data availability and Apple rate limits in OpenASO.",
                        tool.name()
                    ),
                ));
            }
            _ => return Err(invalid()),
        }
        let [part] = result["content"].as_array().ok_or_else(invalid)?.as_slice() else {
            return Err(invalid());
        };
        if part["type"] != "text" {
            return Err(invalid());
        }
        let value: Value = serde_json::from_str(part["text"].as_str().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        if !value.is_object() {
            return Err(invalid());
        }
        Ok(value)
    }

    fn request(&mut self, method: &str, params: Value, write: bool) -> Outcome<Value> {
        self.id += 1;
        let request = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        let mut response = self.post(request.to_string().as_bytes(), false, write)?;
        if response["jsonrpc"] != "2.0" || response["id"] != self.id {
            return Err(invalid());
        }
        if response.get("error").is_some() {
            return Err(Failed::blocked(
                "openaso_rpc",
                "OpenASO rejected a request. Check MCP server version and permissions.",
            ));
        }
        if !response["result"].is_object() {
            return Err(invalid());
        }
        Ok(response["result"].take())
    }

    fn post(&self, data: &[u8], notification: bool, write: bool) -> Outcome<Value> {
        // Keep keywords and app selectors out of process listings. The private
        // directory also isolates curl from project and account settings.
        let dir = self.temp.path();
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(data)?;
        let mut body = std::ffi::OsString::from("@");
        body.push(file.path());
        for attempt in 0..=2 {
            let mut cmd = Command::new("/usr/bin/curl");
            cmd.current_dir(dir)
                .env_clear()
                .env("HOME", dir)
                .args([
                    "-q",
                    "--silent",
                    "--proto",
                    "=http",
                    "--noproxy",
                    "*",
                    "--connect-timeout",
                    "2",
                    "--max-filesize",
                    "4194304",
                    "--header",
                    "Content-Type: application/json",
                    "--header",
                    "Accept: application/json, text/event-stream",
                    "--header",
                    "MCP-Protocol-Version: 2025-06-18",
                    "--write-out",
                    "\n%{http_code}\n%header{retry-after}",
                    "--data-binary",
                ])
                .arg(&body)
                .arg(&self.url);
            let out = operation::capture(cmd, self.deadline, LIMIT + 512)?;
            let mut parts = out.stdout.rsplitn(3, |b| *b == b'\n');
            let after = parts.next();
            let status = parts.next();
            let bytes = parts.next();
            if !out.truncated
                && status.is_some_and(|code| {
                    code.len() == 3 && code != b"000" && code.iter().all(u8::is_ascii_digit)
                })
            {
                crate::profile::http();
            }
            if out.truncated || out.status.code() == Some(63) {
                return Err(invalid());
            }
            let retry = !write && attempt < 2;
            if !out.status.success() {
                if retry && matches!(out.status.code(), Some(7 | 52 | 56)) {
                    self.pause(1)?;
                    continue;
                }
                return Err(Failed::blocked(
                    "openaso_unavailable",
                    "Open OpenASO, enable its local MCP server in Settings and verify the saved port.",
                ));
            }
            let after = after.ok_or_else(invalid)?;
            let status = status.ok_or_else(invalid)?;
            let bytes = bytes.ok_or_else(invalid)?;
            match status {
                b"200" if !notification => {
                    return serde_json::from_slice(bytes).map_err(|_| invalid());
                }
                b"202" if notification && bytes.is_empty() => return Ok(Value::Null),
                b"401" | b"403" => {
                    return Err(Failed::blocked(
                        "openaso_denied",
                        "Local MCP request denied. Verify OpenASO server settings.",
                    ));
                }
                b"429" | b"502" | b"503" | b"504" if retry => {
                    let delay = if after.is_empty() {
                        1
                    } else {
                        std::str::from_utf8(after)
                            .ok()
                            .and_then(|s| s.parse().ok())
                            .ok_or_else(later)?
                    };
                    self.pause(delay)?;
                }
                b"429" | b"502" | b"503" | b"504" => return Err(later()),
                _ => return Err(invalid()),
            }
        }
        Err(later())
    }

    fn pause(&self, secs: u64) -> Outcome {
        let delay = Duration::from_secs(secs);
        if delay >= self.deadline.left()? {
            return Err(later());
        }
        crate::profile::retry();
        std::thread::sleep(delay);
        Ok(())
    }
}

fn later() -> Failed {
    Failed::blocked(
        "openaso_busy",
        "Respect the provider retry interval and retry the read later.",
    )
}
