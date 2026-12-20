//! Management cards for loaded packages. The operator installs the TOML alongside the server.
//! The browser sends a package and action ID, and the supervisor resolves the fixed console command.

use crate::{
    admin::{running, runtime_mods},
    api::Shared,
    http::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashSet, fs::File, io::Read, path::Path};

const MAX_MANIFEST: u64 = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Card {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    actions: Vec<Action>,
    // Older PigeonMoe cards may also describe a settings editor. This panel never
    // opens those paths or passes any of their contents on to the browser.
    #[serde(rename = "config", skip_serializing)]
    _config: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Action {
    id: String,
    label: String,
    #[serde(skip_serializing)]
    command: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    plugin: String,
    action: String,
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn label(value: &str, max_chars: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control)
}

impl Card {
    fn load(dir: &Path, plugin: &str) -> Option<Self> {
        if !valid_id(plugin) {
            return None;
        }
        let cards = dir.join("panel-plugins");
        if !cards.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let path = cards.join(format!("{plugin}.toml"));
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let mut text = String::new();
        File::open(path)
            .ok()?
            .take(MAX_MANIFEST + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() as u64 > MAX_MANIFEST {
            return None;
        }
        Self::parse(&text, plugin)
    }

    fn parse(text: &str, plugin: &str) -> Option<Self> {
        let card: Self = toml::from_str(text).ok()?;
        let mut action_ids = HashSet::new();
        let valid = label(&card.title, 80)
            && (card.description.is_empty() || label(&card.description, 200))
            && card.actions.len() <= 16
            && card.actions.iter().all(|action| {
                valid_id(&action.id)
                    && action_ids.insert(&action.id)
                    && label(&action.label, 60)
                    && action.command.len() <= 256
                    && !action.command.chars().any(char::is_control)
                    && action.command.split_ascii_whitespace().next() == Some(plugin)
                    // Only the supervisor's restart paths perform the required config check.
                    && plugin != "restart"
            });
        valid.then_some(card)
    }
}

pub(super) fn list(shared: &Shared) -> Response {
    let inventory = match running(shared).and_then(|mut game| runtime_mods(&mut game)) {
        Ok(inventory) => inventory,
        Err(response) => return response,
    };
    let plugins: Vec<_> = inventory
        .into_iter()
        .map(|package| {
            let card = Card::load(&shared.dir, &package.id);
            json!({ "id": package.id, "version": package.version, "card": card })
        })
        .collect();
    Response::json(200, &json!({ "plugins": plugins }))
}

pub(super) fn run(shared: &Shared, body: &[u8]) -> Response {
    let Ok(selected) = serde_json::from_slice::<Selection>(body) else {
        return Response::error(400, "the body needs plugin and action IDs");
    };
    let Some(action) = Card::load(&shared.dir, &selected.plugin).and_then(|card| {
        card.actions
            .into_iter()
            .find(|action| action.id == selected.action)
    }) else {
        return Response::error(404, "this plugin action isn't registered");
    };
    let mut game = match running(shared) {
        Ok(game) => game,
        Err(response) => return response,
    };
    match runtime_mods(&mut game) {
        Ok(inventory)
            if inventory
                .iter()
                .any(|package| package.id == selected.plugin) => {}
        Ok(_) => return Response::error(404, "this plugin isn't loaded"),
        Err(response) => return response,
    }
    match game.ask(&format!("console {}", action.command)) {
        Ok(reply) => {
            crate::supervisor::note(
                shared,
                "INFO",
                &format!(
                    "Panel plugin action: {} {}",
                    selected.plugin, selected.action
                ),
            );
            Response::json(200, &reply)
        }
        Err(e) => Response::error(409, &format!("the game didn't answer: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_expose_labels_and_restrict_actions_to_the_owning_command() {
        let text = r#"
            title = "Example plugin"
            [[actions]]
            id = "status"
            label = "Read status"
            command = "example status"
            [config]
            file = "config/private.toml"
            [[config.fields]]
            id = "example_option"
        "#;
        let card = Card::parse(text, "example").unwrap();
        let value = serde_json::to_value(card).unwrap();
        assert_eq!(
            value["actions"],
            json!([{ "id": "status", "label": "Read status" }])
        );
        assert!(value.get("config").is_none());
        assert!(Card::parse(text, "another_plugin").is_none());
        assert!(Card::parse(&text.replace("example status", "restart"), "restart").is_none());
        assert!(
            Card::parse(
                &format!(
                    "{text}\n[[actions]]\nid='status'\nlabel='Other'\ncommand='example other'"
                ),
                "example"
            )
            .is_none()
        );
        assert!(
            Card::parse(
                &text.replace("example status", "example status\\nstop"),
                "example"
            )
            .is_none()
        );
        assert!(Card::parse(&text.replace("example status", "stop"), "example").is_none());
        assert!(Card::load(Path::new("."), "../elsewhere").is_none());
    }

    #[test]
    fn panel_actions_require_a_session_and_a_currently_loaded_package() {
        use crate::{
            api::Phase,
            http::Request,
            panel::{SESSION_HEADER, handle},
        };
        use std::{
            fs,
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            time::{Duration, Instant},
        };

        let dir = std::env::temp_dir().join(format!("horizon-plugin-card-{}", std::process::id()));
        let cards = dir.join("panel-plugins");
        fs::create_dir_all(&cards).unwrap();
        fs::write(
            cards.join("slimefun.toml"),
            r#"title = "远古工艺"
               [[actions]]
               id = "status"
               label = "查看状态"
               command = "slimefun status"
               [config]
               file = "config/slimefun-server.toml"
               world_override = true"#,
        )
        .unwrap();
        let shared = Shared::with_install(&dir, None);
        let address = "127.0.0.1:8130".parse().unwrap();
        let mut request = Request {
            method: "GET".into(),
            path: "/api/v1/panel/plugins".into(),
            query: String::new(),
            headers: vec![("host".into(), "127.0.0.1:8130".into())],
            body: Vec::new(),
        };
        assert_eq!(handle(&shared, address, &request).status, 401);
        let session = shared.panel.lock().unwrap().open_session(Instant::now());
        request.headers.push((SESSION_HEADER.into(), session));
        shared.set_phase(Phase::Stopped);
        assert_eq!(handle(&shared, address, &request).status, 409);

        // Only the engine transport is simulated. Each action must check the running
        // inventory on the same connection as the command, even after a successful list.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = horizon_server_launch::control_path(&dir);
        fs::create_dir_all(endpoint.parent().unwrap()).unwrap();
        fs::write(
            endpoint,
            json!({
                "port": listener.local_addr().unwrap().port(),
                "token": "test-token"
            })
            .to_string(),
        )
        .unwrap();
        let peer = std::thread::spawn(move || {
            let loaded = json!({"mods":[{"id":"slimefun","version":"1"}]});
            for (inventory, run) in [
                (&loaded, false),
                (&json!({"mods":[]}), false),
                (&loaded, true),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut exchange = |expected: &str, response: &serde_json::Value| {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert_eq!(line.trim(), expected);
                    writeln!(socket, "{response}").unwrap();
                };
                exchange("auth test-token", &json!({"ok":true}));
                exchange("server-mods", inventory);
                if run {
                    exchange("console slimefun status", &json!({"output":["Running"]}));
                }
            }
        });
        shared.set_phase(Phase::Running);
        let list = handle(&shared, address, &request);
        assert_eq!(list.status, 200);
        let data: serde_json::Value = serde_json::from_str(&list.body).unwrap();
        assert_eq!(
            data["plugins"][0]["card"]["actions"],
            json!([{"id":"status","label":"查看状态"}])
        );
        request.method = "POST".into();
        request.path.push_str("/action");
        request.body = br#"{"plugin":"slimefun","action":"status","command":"stop"}"#.to_vec();
        assert_eq!(handle(&shared, address, &request).status, 403);
        request.headers.push(("x-horizon".into(), "1".into()));
        assert_eq!(handle(&shared, address, &request).status, 400);
        request.body = br#"{"plugin":"slimefun","action":"status"}"#.to_vec();
        assert_eq!(handle(&shared, address, &request).status, 404);
        let reply = handle(&shared, address, &request);
        assert_eq!(reply.status, 200);
        assert!(reply.body.contains("Running"));
        peer.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
