//! PigeonAuth's local service and the admission screen before any player state exists.
mod room;

use horizon_core::nbt::Tag;
use horizon_protocol::{
    connection::Connection,
    packets::{configuration as cfg, play},
};
use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub const MOD_ID: &str = "pigeonauth";
pub(super) const LOGIN_LIMIT: Duration = Duration::from_secs(60);
const ATTEMPTS_PER_FORM: usize = 5;
const LOGIN_KEEP_ALIVE: Duration = Duration::from_secs(15);
const STATUS_INTERVAL: Duration = Duration::from_secs(15);
const STATUS_TIMEOUT: Duration = Duration::from_secs(1);
/// Custom dialog actions for offline admission and premium password setup.
pub const SUBMIT: &str = "pigeonauth:submit";
pub const SET: &str = "pigeonauth:set";
pub(super) const UNAVAILABLE: Message =
    Message("unavailable", "PigeonAuth 暂时无法处理登录，请稍后再试。");
pub(super) const RESERVED: Message = Message(
    "reserved",
    "此 ID 归正版玩家所有。请从正版入口登录后设置离线密码。",
);
const RETRY: Message = Message("retry", "账号状态已变更，请重新连接。");
const BUSY: Message = Message("busy", "尝试次数过多，请稍后再试。");
const TIMEOUT: Message = Message("timeout", "认证超时，请重新连接。");
const FORMAT: Message = Message(
    "password_format",
    "请输入 10–64 个字符的服务器专用密码，不能含控制字符。",
);
const SET_COOLDOWN: Message = Message("set_cooldown", "每 8 秒可提交一次离线密码，请稍后重试。");
const WRONG: Message = Message("wrong_password", "密码错误，请再试一次。");
const REGISTERED: Message = Message("registered", "注册成功。请重新输入密码完成登录。");
const SET_OK: Message = Message(
    "set_ok",
    "[PigeonAuth] 已设置离线密码。改名后请用新的正版 ID 连接。",
);

#[derive(Clone, Copy)]
pub(super) struct Message(&'static str, &'static str);
impl Message {
    pub fn tag(self) -> Tag {
        Tag::compound([
            ("translate", string(&format!("pigeonauth.{}", self.0))),
            ("fallback", string(self.1)),
        ])
    }
}

fn string(value: &str) -> Tag {
    Tag::String(value.into())
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Decision {
    Ready,
    Prompt,
    Register { uuid: String },
    Login { uuid: String },
    Denied,
    BadPassword,
    BadFormat,
    Retry,
    Busy,
}

pub struct Config {
    host: String,
    origin: String,
    key: String,
    agent: ureq::Agent,
    version: Mutex<Option<String>>,
    login_keep_alive: Duration,
    observers: AtomicUsize,
}

impl Config {
    /// Dedicated-only. Installations without this environment retain vanilla authentication.
    pub fn from_env(online: bool, forwarding: bool) -> Result<Option<Arc<Self>>, String> {
        use horizon_server_files::pigeon_auth::Settings;
        let Some(Settings { host, origin, key }) =
            Settings::from_env(std::path::Path::new("."), online, forwarding)?
        else {
            return Ok(None);
        };
        let config = Arc::new(Self {
            host,
            origin,
            key,
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(7))
                .try_proxy_from_env(false)
                .redirects(0)
                .build(),
            version: Mutex::new(None),
            login_keep_alive: LOGIN_KEEP_ALIVE,
            observers: AtomicUsize::new(0),
        });
        Self::watch_sidecar_version(&config);
        Ok(Some(config))
    }

    /// Reads the last status probe without making the game or Panel wait on HTTP.
    pub fn sidecar_version(&self) -> Option<String> {
        self.version.lock().ok()?.clone()
    }

    fn watch_sidecar_version(config: &Arc<Self>) {
        let weak = Arc::downgrade(config);
        let _ = std::thread::Builder::new()
            .name("pigeonauth-status".into())
            .spawn(move || {
                let agent = ureq::builder()
                    .timeout_connect(STATUS_TIMEOUT)
                    .timeout(STATUS_TIMEOUT)
                    .try_proxy_from_env(false)
                    .redirects(0)
                    .build();
                while let Some(config) = weak.upgrade() {
                    config.refresh_sidecar_version(&agent);
                    drop(config);
                    std::thread::sleep(STATUS_INTERVAL);
                }
            });
    }

    fn refresh_sidecar_version(&self, agent: &ureq::Agent) {
        #[derive(Deserialize)]
        struct Status {
            version: String,
        }

        let version = agent
            .get(&format!("{}/v1/status", self.origin))
            .set("Authorization", &format!("Bearer {}", self.key))
            .call()
            .ok()
            .and_then(|response| {
                serde_json::from_reader::<_, Status>(std::io::Read::take(
                    response.into_reader(),
                    256,
                ))
                .ok()
            })
            .map(|status| status.version)
            .filter(|version| {
                (1..=64).contains(&version.len())
                    && version.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+')
                    })
            });
        if let Ok(mut observed) = self.version.lock() {
            *observed = version;
        }
    }

    pub(super) fn offline_host(&self, host: &str) -> bool {
        host.strip_suffix('.')
            .unwrap_or(host)
            .eq_ignore_ascii_case(&self.host)
    }

    pub(super) fn request(
        &self,
        action: &str,
        name: &str,
        uuid: u128,
        ip: IpAddr,
        password: Option<&str>,
    ) -> Result<Decision, Message> {
        #[derive(serde::Serialize)]
        struct Request<'a> {
            action: &'a str,
            name: &'a str,
            uuid: String,
            ip: IpAddr,
            password: Option<&'a str>,
        }
        let body = serde_json::to_vec(&Request {
            action,
            name,
            uuid: format!("{uuid:032x}"),
            ip,
            password,
        })
        .map_err(|_| UNAVAILABLE)?;
        let mut request = self.agent.post(&format!("{}/v1/auth", self.origin));
        if action == "observe" {
            request = request.timeout(Duration::from_secs(1));
        }
        let response = request
            .set("Authorization", &format!("Bearer {}", self.key))
            .set("Content-Type", "application/json")
            .send_bytes(&body)
            .map_err(|_| UNAVAILABLE)?;
        serde_json::from_reader(std::io::Read::take(response.into_reader(), 1024))
            .map_err(|_| UNAVAILABLE)
    }
}

const PREMIUM_OBSERVE_RETRIES: u8 = 4;
const PREMIUM_OBSERVE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_OBSERVERS: usize = 4;
type Observation = mpsc::Receiver<Result<Decision, Message>>;

/// Limit concurrent sidecar work even when many players load at the same time.
/// Dropping the closure also releases the slot if spawning its worker fails.
struct Observer(Arc<Config>);

impl Drop for Observer {
    fn drop(&mut self) {
        self.0.observers.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Observer {
    fn start(config: &Arc<Config>, name: &str, uuid: u128, ip: IpAddr) -> Option<Observation> {
        config
            .observers
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_OBSERVERS).then_some(count + 1)
            })
            .ok()?;
        let observer = Self(Arc::clone(config));
        let name = name.to_owned();
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("pigeonauth-observe".into())
            .spawn(move || {
                let result = observer.0.request("observe", &name, uuid, ip, None);
                drop(observer);
                let _ = sender.send(result);
            })
            .ok()?;
        Some(receiver)
    }
}

/// A verified connection owns its own reply channel. A late response after
/// disconnect can never authorize a new session, even for the same UUID.
#[derive(Default)]
pub(super) enum PremiumSetup {
    #[default]
    Inactive,
    Prompt,
    AwaitingPlay(Option<Observation>),
    Retry {
        remaining: u8,
        next: Instant,
        response: Option<Observation>,
    },
}

impl PremiumSetup {
    /// Start recording the verified name now, without delaying login or
    /// showing a password dialog before the client has loaded the world.
    pub(super) fn observe(config: &Arc<Config>, name: &str, uuid: u128, ip: IpAddr) -> Self {
        Self::AwaitingPlay(Observer::start(config, name, uuid, ip))
    }

    pub(super) fn can_set_password(&self) -> bool {
        matches!(self, Self::Prompt)
    }

    pub(super) fn player_loaded(&mut self, now: Instant) {
        if let Self::AwaitingPlay(response) = self {
            *self = Self::Retry {
                remaining: PREMIUM_OBSERVE_RETRIES,
                next: now + PREMIUM_OBSERVE_INTERVAL,
                response: response.take(),
            };
        }
    }

    /// Poll without blocking the network thread. True delivers the one deferred dialog.
    pub(super) fn tick(
        &mut self,
        now: Instant,
        config: Option<&Arc<Config>>,
        name: &str,
        uuid: u128,
        ip: IpAddr,
    ) -> bool {
        let Self::Retry {
            remaining,
            next,
            response,
        } = self
        else {
            return false;
        };
        if let Some(receiver) = response {
            match receiver.try_recv() {
                Ok(Ok(Decision::Prompt)) => {
                    *self = Self::Prompt;
                    return true;
                }
                Ok(Ok(Decision::Busy | Decision::Retry)) => *response = None,
                Ok(Ok(_)) => {
                    *self = Self::Inactive;
                    return false;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => *response = None,
            }
        }
        let Some(config) = config.filter(|_| now >= *next) else {
            return false;
        };
        let Some(receiver) = Observer::start(config, name, uuid, ip) else {
            // The service has not been contacted. Spread waiting connections
            // out without spending their quick retries on local contention.
            *next = now + Duration::from_millis(1_000 + (uuid % 4_000) as u64);
            return false;
        };
        *response = Some(receiver);
        *remaining = remaining.saturating_sub(1);
        // Allow quick restarts, then spread longer outages across 30 seconds.
        // Do not depend on /v1/status, which older sidecars do not expose.
        let delay = if *remaining == 0 {
            Duration::from_secs(60 + (uuid % 30) as u64)
        } else {
            PREMIUM_OBSERVE_INTERVAL
        };
        *next = now + delay;
        false
    }
}

#[derive(Clone, Copy)]
pub(super) enum Form {
    Register,
    Login,
    Set,
}

fn form(kind: Form, error: Option<Message>) -> Tag {
    let (title, button, action) = match kind {
        Form::Register => (
            Message("register", "注册离线账号"),
            Message("submit_register", "注册"),
            SUBMIT,
        ),
        Form::Login => (
            Message("login", "登录离线账号"),
            Message("submit_login", "登录"),
            SUBMIT,
        ),
        Form::Set => (
            Message("set", "设置离线登录密码"),
            Message("submit_set", "保存密码"),
            SET,
        ),
    };
    Tag::compound([
        ("type", string("minecraft:multi_action")),
        ("title", title.tag()),
        (
            "can_close_with_escape",
            Tag::Byte(i8::from(matches!(kind, Form::Set))),
        ),
        (
            "after_action",
            string(if matches!(kind, Form::Set) {
                "close"
            } else {
                "wait_for_response"
            }),
        ),
        (
            "body",
            Tag::compound([
                ("type", string("minecraft:plain_message")),
                ("contents", error.unwrap_or(FORMAT).tag()),
            ]),
        ),
        (
            "inputs",
            Tag::List(vec![Tag::compound([
                ("type", string("minecraft:text")),
                ("key", string("password")),
                ("label", Message("password", "密码").tag()),
                ("max_length", Tag::Int(64)),
            ])]),
        ),
        (
            "actions",
            Tag::List(vec![Tag::compound([
                ("label", button.tag()),
                (
                    "action",
                    Tag::compound([
                        ("type", string("minecraft:dynamic/custom")),
                        ("id", string(action)),
                    ]),
                ),
            ])]),
        ),
    ])
}

pub(super) fn show_setup(sender: &super::PlayerSender, error: Option<Message>) {
    sender.send(setup_dialog(error).encode());
}

fn setup_dialog(error: Option<Message>) -> play::Clientbound {
    play::Clientbound::ShowDialog(play::ShowDialog {
        dialog: play::DialogHolder::Direct(form(Form::Set, error)),
    })
}

pub(super) fn send_set_result(sender: &super::PlayerSender, result: Result<Decision, Message>) {
    let message = match result {
        Ok(Decision::Ready) => SET_OK,
        Ok(Decision::BadFormat) => return show_setup(sender, Some(FORMAT)),
        Ok(Decision::Busy) => return show_setup(sender, Some(BUSY)),
        Err(_) => return show_setup(sender, Some(UNAVAILABLE)),
        Ok(Decision::Denied) => RETRY,
        _ => UNAVAILABLE,
    };
    send_chat(sender, message.tag());
}

fn send_chat(sender: &super::PlayerSender, content: Tag) {
    sender.send(
        play::Clientbound::SystemChat(play::SystemChat {
            content,
            overlay: false,
        })
        .encode(),
    );
}

fn password(click: &cfg::CustomClickAction) -> Option<String> {
    let Tag::String(value) = click.payload.as_ref()?.get("password")? else {
        return None;
    };
    let password = value.to_string_lossy();
    (password.len() <= 256).then_some(password)
}

/// The play dialog closes on submit. Reopen it with an empty field on rejection.
pub(super) fn begin_set(
    sender: &super::PlayerSender,
    click: &cfg::CustomClickAction,
    last_attempt: &mut Option<Instant>,
    now: Instant,
) -> Option<String> {
    // Match the sidecar's valid_password before charging an attempt for hashing.
    let Some(password) = password(click).filter(|value| {
        (10..=64).contains(&value.chars().count()) && !value.chars().any(char::is_control)
    }) else {
        show_setup(sender, Some(FORMAT));
        return None;
    };
    if last_attempt.is_some_and(|last| now.duration_since(last) < Duration::from_secs(8)) {
        show_setup(sender, Some(SET_COOLDOWN));
        return None;
    }
    *last_attempt = Some(now);
    Some(password)
}

#[derive(Default)]
pub(super) struct LoginMetadata {
    pub info: Option<cfg::ClientInformation>,
    pub brand: Option<(i32, Vec<u8>)>,
}

pub(super) struct Pending<'a> {
    pub config: &'a Config,
    pub address: SocketAddr,
    pub form: Form,
    pub payloads: &'a crate::raw_payloads::Local,
}

impl Pending<'_> {
    /// Only the encrypted password route enters the private scene. Admission
    /// waits for the second configuration, after a separate successful login.
    pub fn authenticate(
        &mut self,
        c: &mut Connection,
        sync: &super::data::SyncData,
        name: &str,
        uuid: u128,
        deadline: Instant,
    ) -> Option<LoginMetadata> {
        let mut room = room::Room::default();
        let result = (|| {
            room.enter(c, sync, self.payloads, deadline)?;
            self.prompt(c, &mut room, name, uuid, deadline)?;
            room.leave(c, deadline)?;
            c.reader
                .set_deadline(None, self.config.login_keep_alive)
                .map_err(|_| TIMEOUT)?;
            Ok(())
        })();
        match result {
            Ok(()) => Some(room.metadata),
            Err(reason) => {
                room.disconnect(c, reason);
                None
            }
        }
    }

    fn prompt(
        &mut self,
        c: &mut Connection,
        room: &mut room::Room,
        name: &str,
        uuid: u128,
        deadline: Instant,
    ) -> Result<(), Message> {
        let mut error = None;
        // The ordinary configuration keep-alive loop starts only after admission.
        // Wait for human input without letting a silent server time out the client.
        let interval = self.config.login_keep_alive;
        let mut next_ping = Instant::now() + interval;
        let mut sequence = 0;
        let mut pending_ping = None;
        let mut attempts = 0;
        while attempts < ATTEMPTS_PER_FORM {
            attempts += 1;
            c.send(
                &play::Clientbound::ShowDialog(play::ShowDialog {
                    dialog: play::DialogHolder::Direct(form(self.form, error)),
                })
                .encode(),
            )
            .map_err(|_| TIMEOUT)?;
            let password = loop {
                let now = Instant::now();
                if now >= deadline {
                    return Err(TIMEOUT);
                }
                if now >= next_ping {
                    if pending_ping.is_some() {
                        return Err(TIMEOUT);
                    }
                    sequence += 1;
                    c.send(&play::Clientbound::KeepAlive(cfg::KeepAlive { id: sequence }).encode())
                        .map_err(|_| TIMEOUT)?;
                    pending_ping = Some(sequence);
                    next_ping = now + interval;
                }
                // A partial packet survives the wake-up for a ping. Neither
                // metadata nor a matching reply can renew the login deadline.
                c.reader
                    .set_deadline(Some(next_ping.min(deadline)), interval)
                    .map_err(|_| TIMEOUT)?;
                let (id, bytes) = match c.recv() {
                    Ok(packet) if Instant::now() < deadline => packet,
                    Err(e) if e.is_timed_out() => continue,
                    _ => return Err(TIMEOUT),
                };
                if let Some(click) = room.input(c, id, &bytes, &mut pending_ping)? {
                    break password(&click);
                }
            };
            let Some(password) = password else {
                error = Some(FORMAT);
                continue;
            };
            let action = if matches!(self.form, Form::Register) {
                "register"
            } else {
                "verify"
            };
            let decision =
                self.config
                    .request(action, name, uuid, self.address.ip(), Some(&password));
            if Instant::now() >= deadline {
                return Err(TIMEOUT);
            }
            let decision = match decision {
                Ok(decision) => decision,
                Err(message) => {
                    error = Some(message);
                    continue;
                }
            };
            match decision {
                Decision::Ready if matches!(self.form, Form::Login) => {
                    return Ok(());
                }
                Decision::Login { uuid: account }
                    if matches!(self.form, Form::Register)
                        && u128::from_str_radix(&account, 16) == Ok(uuid) =>
                {
                    // Registration does not prove the separate login. Only a
                    // confirmed transition gets fresh attempts, never more time.
                    self.form = Form::Login;
                    attempts = 0;
                    error = Some(REGISTERED);
                }
                Decision::BadPassword => error = Some(WRONG),
                Decision::BadFormat => error = Some(FORMAT),
                Decision::Denied => return Err(RESERVED),
                Decision::Busy => return Err(BUSY),
                _ => return Err(RETRY),
            }
        }
        Err(BUSY)
    }
}

pub(super) fn begin(
    config: &Config,
    name: &str,
    address: SocketAddr,
) -> Result<(u128, Form), Message> {
    // Namespace separate from pre-PigeonAuth playerdata, which did not prove ownership.
    let candidate = horizon_protocol::crypto::offline_uuid(&format!(
        "PigeonAuth:offline:{}",
        name.to_ascii_lowercase()
    ));
    let (uuid, form) = match config.request("begin", name, candidate, address.ip(), None)? {
        Decision::Register { uuid } => (uuid, Form::Register),
        Decision::Login { uuid } => (uuid, Form::Login),
        Decision::Denied => return Err(RESERVED),
        Decision::Busy => return Err(BUSY),
        _ => return Err(UNAVAILABLE),
    };
    if uuid.len() != 32 || !uuid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UNAVAILABLE);
    }
    let uuid = u128::from_str_radix(&uuid, 16).map_err(|_| UNAVAILABLE)?;
    if uuid == 0 || (matches!(form, Form::Register) && uuid != candidate) {
        return Err(UNAVAILABLE);
    }
    Ok((uuid, form))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::{Lan, NetConfig, OnlineMode, data::SyncData};
    use horizon_protocol::{
        PROTOCOL_VERSION,
        crypto::{
            KeyExchange, OPTION_ENCRYPTION, Peer, SessionInfo, SessionKeys, offline_uuid,
            public_key_from_der,
        },
        login_client::apply_connection_options,
        packets::{Empty, handshake, login},
    };
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
    };

    fn accept_request(listener: &TcpListener, deadline: Instant) -> TcpStream {
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no PigeonAuth request received");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
    }

    fn service_request(
        listener: &TcpListener,
        deadline: Instant,
    ) -> (TcpStream, serde_json::Value) {
        let mut stream = accept_request(listener, deadline);
        let mut reader = BufReader::new(&mut stream);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse().unwrap());
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).unwrap();
        (stream, serde_json::from_slice(&body).unwrap())
    }

    fn service_reply(stream: &mut TcpStream, result: serde_json::Value) {
        let result = result.to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",
            result.len()
        )
        .unwrap();
    }

    #[test]
    fn sidecar_version_uses_keyed_status_with_an_empty_fallback_for_older_sidecars() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        backend.set_nonblocking(true).unwrap();
        let config = Config {
            host: "offline.example.com".into(),
            origin: format!("http://{}", backend.local_addr().unwrap()),
            key: "test-status-key".into(),
            agent: ureq::builder()
                .try_proxy_from_env(false)
                .timeout(Duration::from_secs(3))
                .try_proxy_from_env(false)
                .redirects(0)
                .build(),
            version: Mutex::new(None),
            login_keep_alive: LOGIN_KEEP_ALIVE,
            observers: AtomicUsize::new(0),
        };
        let (request_seen, first_request) = mpsc::channel();
        let (send_version, allow_reply) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                for first in [true, false] {
                    let mut stream = accept_request(&backend, deadline);
                    let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
                    assert_eq!(lines.next().as_deref(), Some("GET /v1/status HTTP/1.1"));
                    let headers: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
                    assert!(headers.iter().any(|line| line.split_once(": ").is_some_and(|(name, value)| {
                        name.eq_ignore_ascii_case("Authorization") && value == "Bearer test-status-key"
                    })));
                    if first {
                        request_seen.send(()).unwrap();
                        allow_reply.recv_timeout(Duration::from_secs(3)).unwrap();
                        service_reply(&mut stream, serde_json::json!({"version":"0.1.4"}));
                    } else {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                }
            });
            let refresh = scope.spawn(|| config.refresh_sidecar_version(&config.agent));
            first_request.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(config.sidecar_version(), None);
            send_version.send(()).unwrap();
            refresh.join().unwrap();
            assert_eq!(config.sidecar_version().as_deref(), Some("0.1.4"));

            config.refresh_sidecar_version(&config.agent);
            assert_eq!(config.sidecar_version(), None);
        });
    }

    #[test]
    fn verified_players_receive_a_dismissible_password_dialog_in_play() {
        let play::Clientbound::ShowDialog(play::ShowDialog {
            dialog: play::DialogHolder::Direct(dialog),
        }) = setup_dialog(None)
        else {
            panic!("expected the setup dialog to open directly");
        };
        assert_eq!(
            dialog.get("title").unwrap().get("translate"),
            Some(&string("pigeonauth.set"))
        );
        let dialog = crate::dialog::Dialog::parse(&dialog).expect("valid play dialog");
        assert!(dialog.can_close_with_escape);
        assert_eq!(dialog.inputs.len(), 1);
        assert_eq!(dialog.after_action, crate::dialog::AfterAction::Close);
    }

    #[test]
    fn premium_setup_accepts_immediate_format_corrections_and_reports_the_cooldown() {
        let (tx, rx) = mpsc::channel();
        let sender = crate::lan::PlayerSender::new(tx, Arc::default());
        let mut last_attempt = None;
        let mut submit = |input: &str, now| {
            let click = cfg::CustomClickAction {
                id: SET.into(),
                payload: Some(Tag::compound([("password", string(input))])),
            };
            begin_set(&sender, &click, &mut last_attempt, now)
        };
        let check_dialog = |input: &str, message: &str| {
            let crate::lan::Out::Packet(bytes) = rx.try_recv().expect("missing setup feedback")
            else {
                panic!("expected a play packet");
            };
            assert!(!bytes.windows(input.len()).any(|s| s == input.as_bytes()));
            let mut reader = horizon_protocol::buf::Reader::new(&bytes);
            let id = reader.varint().unwrap();
            let play::Clientbound::ShowDialog(play::ShowDialog {
                dialog: play::DialogHolder::Direct(dialog),
            }) = play::Clientbound::decode(id, reader.rest()).unwrap()
            else {
                panic!("expected a fresh password dialog");
            };
            assert_eq!(
                dialog.get("title").unwrap().get("translate"),
                Some(&string("pigeonauth.set"))
            );
            assert_eq!(
                dialog
                    .get("body")
                    .unwrap()
                    .get("contents")
                    .unwrap()
                    .get("translate"),
                Some(&string(message))
            );
        };

        let now = Instant::now();
        for invalid in ["字".repeat(9), "x".repeat(65), "test\nformat".into()] {
            assert!(submit(&invalid, now).is_none());
            check_dialog(&invalid, "pigeonauth.password_format");
        }
        let corrected = "字".repeat(10);
        assert!(submit(&corrected, now).as_deref() == Some(corrected.as_str()));
        // Set closes the dialog on submit. A temporary sidecar failure should
        // allow another attempt in play, without echoing the previous password.
        send_set_result(&sender, Err(UNAVAILABLE));
        check_dialog(&corrected, "pigeonauth.unavailable");
        let next = "y".repeat(64);
        assert!(submit(&next, now + Duration::from_secs(7)).is_none());
        check_dialog(&next, "pigeonauth.set_cooldown");
        assert!(submit(&next, now + Duration::from_secs(8)).as_deref() == Some(next.as_str()));
        send_set_result(&sender, Ok(Decision::Busy));
        check_dialog(&next, "pigeonauth.busy");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn an_unavailable_premium_observation_retries_once_at_a_time_after_world_load() {
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let (name, uuid) = ("VerifiedFixture", 42);
        for (status, should_prompt) in [("prompt", true), ("ready", false)] {
            let backend = TcpListener::bind("127.0.0.1:0").unwrap();
            backend.set_nonblocking(true).unwrap();
            let config = Arc::new(Config {
                host: "offline.example.com".into(),
                origin: format!("http://{}", backend.local_addr().unwrap()),
                key: "test-key".into(),
                agent: ureq::AgentBuilder::new().build(),
                version: Mutex::new(None),
                login_keep_alive: LOGIN_KEEP_ALIVE,
                observers: AtomicUsize::new(0),
            });
            let (retry_seen, retry_received) = mpsc::channel();
            let (reply, released) = mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let expected = serde_json::json!({
                        "action": "observe", "name": name, "uuid": format!("{uuid:032x}"),
                        "ip": "127.0.0.1", "password": null,
                    });
                    // The initial request waits for its one-second HTTP deadline.
                    let (_unanswered, first) = service_request(&backend, deadline);
                    assert_eq!(first, expected);
                    let (mut retry, second) = service_request(&backend, deadline);
                    assert_eq!(second, expected);
                    retry_seen.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(3)).unwrap();
                    assert!(matches!(backend.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                    service_reply(&mut retry, serde_json::json!({"status": status}));
                });

                let mut setup = PremiumSetup::observe(&config, name, uuid, ip);
                assert!(matches!(setup, PremiumSetup::AwaitingPlay(Some(_))));
                let now = Instant::now();
                let due = now + PREMIUM_OBSERVE_INTERVAL;
                let mut offline = PremiumSetup::default();
                offline.player_loaded(now);
                assert!(!offline.tick(due, Some(&config), name, uuid, ip));
                assert!(!offline.can_set_password());
                assert!(!setup.tick(due, Some(&config), name, uuid, ip));
                assert!(!setup.can_set_password());
                setup.player_loaded(now);
                assert!(!setup.tick(now, Some(&config), name, uuid, ip));
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    assert!(!setup.tick(due, Some(&config), name, uuid, ip));
                    if retry_received.try_recv().is_ok() {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the first request did not time out"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                setup.player_loaded(due);
                assert!(!setup.tick(
                    due + PREMIUM_OBSERVE_INTERVAL,
                    Some(&config),
                    name,
                    uuid,
                    ip
                ));
                assert!(matches!(setup, PremiumSetup::Retry {
                    remaining, response: Some(_), ..
                } if remaining == PREMIUM_OBSERVE_RETRIES - 1));
                assert!(!setup.can_set_password());
                reply.send(()).unwrap();

                let deadline = Instant::now() + Duration::from_secs(3);
                let prompted = loop {
                    let prompted = setup.tick(due, Some(&config), name, uuid, ip);
                    if !matches!(setup, PremiumSetup::Retry { .. }) {
                        break prompted;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the recovered sidecar did not answer"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                };
                assert_eq!(prompted, should_prompt);
                assert_eq!(setup.can_set_password(), should_prompt);
                setup.player_loaded(due);
                assert!(!setup.tick(
                    due + PREMIUM_OBSERVE_INTERVAL,
                    Some(&config),
                    name,
                    uuid,
                    ip
                ));
            });
        }
    }

    #[test]
    fn a_late_prompt_for_a_disconnected_profile_cannot_reach_its_new_session() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        backend.set_nonblocking(true).unwrap();
        let config = Arc::new(fixture_auth(&backend));
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(4);
        // Both observe calls return before the sidecar has replied.
        let old = PremiumSetup::observe(&config, "OldName", 7, ip);
        let (mut former, body) = service_request(&backend, deadline);
        assert_eq!(body["name"], "OldName");
        drop(old);
        let mut session = PremiumSetup::observe(&config, "NewName", 7, ip);
        let (mut current, body) = service_request(&backend, deadline);
        assert_eq!(body["name"], "NewName");
        service_reply(&mut former, serde_json::json!({"status":"prompt"}));
        service_reply(&mut current, serde_json::json!({"status":"ready"}));
        session.player_loaded(now);
        loop {
            assert!(!session.tick(now, Some(&config), "NewName", 7, ip));
            assert!(!session.can_set_password());
            if matches!(session, PremiumSetup::Inactive) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_busy_observer_pool_defers_the_dialog_until_a_slot_and_world_are_ready() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        backend.set_nonblocking(true).unwrap();
        let config = Arc::new(fixture_auth(&backend));
        let now = Instant::now();
        let deadline = now + Duration::from_secs(4);
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let mut held = Vec::new();
        for uuid in 1..=4 {
            let session = PremiumSetup::observe(&config, "Verified", uuid, ip);
            held.push((uuid, session, service_request(&backend, deadline).0));
        }
        let mut waiting = PremiumSetup::observe(&config, "Waiting", 42, ip);
        assert!(matches!(waiting, PremiumSetup::AwaitingPlay(None)));
        assert!(!waiting.tick(now, Some(&config), "Waiting", 42, ip));
        assert!(!waiting.can_set_password());
        waiting.player_loaded(now);
        for seconds in [5, 10, 15, 20] {
            let at = now + Duration::from_secs(seconds);
            assert!(!waiting.tick(at, Some(&config), "Waiting", 42, ip));
            assert!(!waiting.can_set_password());
        }
        for (uuid, mut session, mut stream) in held {
            service_reply(&mut stream, serde_json::json!({"status":"prompt"}));
            assert!(!session.tick(now, Some(&config), "Verified", uuid, ip));
            assert!(!session.can_set_password());
            session.player_loaded(now);
            while !session.tick(now, Some(&config), "Verified", uuid, ip) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(session.can_set_password());
        }
        let due = now + Duration::from_secs(25);
        assert!(!waiting.tick(due, Some(&config), "Waiting", 42, ip));
        let (mut request, body) = service_request(&backend, deadline);
        assert_eq!(body["name"], "Waiting");
        service_reply(&mut request, serde_json::json!({"status":"prompt"}));
        while !waiting.tick(due, Some(&config), "Waiting", 42, ip) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(waiting.can_set_password());
        assert!(matches!(backend.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }

    #[test]
    fn premium_setup_recovers_after_a_long_outage_without_rejoining() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        backend.set_nonblocking(true).unwrap();
        let config = Arc::new(fixture_auth(&backend));
        let now = Instant::now();
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let tick = |setup: &mut PremiumSetup, seconds| {
            setup.tick(
                now + Duration::from_secs(seconds),
                Some(&config),
                "NewName",
                42,
                ip,
            )
        };
        let deadline = now + Duration::from_secs(5);
        let mut setup = PremiumSetup::AwaitingPlay(None);
        setup.player_loaded(now);
        for seconds in [5, 10, 15, 20] {
            assert!(!tick(&mut setup, seconds));
            let (mut request, body) = service_request(&backend, deadline);
            assert_eq!(body["action"], "observe");
            assert_eq!(body["name"], "NewName");
            assert_eq!(body["uuid"], format!("{:032x}", 42));
            request.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            while matches!(
                setup,
                PremiumSetup::Retry {
                    response: Some(_),
                    ..
                }
            ) {
                assert!(Instant::now() < deadline);
                assert!(!tick(&mut setup, seconds));
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(!tick(&mut setup, 79));
        assert!(matches!(setup, PremiumSetup::Retry { response: None, .. }));
        assert!(!setup.can_set_password());
        assert!(!tick(&mut setup, 110));
        let (mut request, body) = service_request(&backend, deadline);
        assert_eq!(body["action"], "observe");
        service_reply(&mut request, serde_json::json!({"status": "prompt"}));
        while !tick(&mut setup, 110) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(setup.can_set_password());
        assert!(!tick(&mut setup, 300));
        assert!(matches!(backend.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }

    fn fixture_auth(backend: &TcpListener) -> Config {
        Config {
            host: "offline.example.com".into(),
            origin: format!("http://{}", backend.local_addr().unwrap()),
            key: "test-key".into(),
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(3))
                .try_proxy_from_env(false)
                .redirects(0)
                .build(),
            version: Mutex::new(None),
            login_keep_alive: LOGIN_KEEP_ALIVE,
            observers: AtomicUsize::new(0),
        }
    }

    fn connect(auth: Config, online: Option<u128>, prompt: Duration) -> (Lan, Connection) {
        let config = NetConfig {
            online: Some(Arc::new(OnlineMode::generate(false).unwrap())),
            pigeon_auth: Some(Arc::new(auth)),
            listen: false,
            ..NetConfig::loopback(0, "PigeonAuth".into(), 8)
        };
        // Nonzero, distinct indexes catch hardcoded or interchanged registry ids.
        let mut sync = SyncData::empty();
        sync.dynamic.registries.insert(
            "minecraft:dimension_type".into(),
            vec![
                ("minecraft:the_nether".into(), None),
                ("minecraft:overworld".into(), None),
            ],
        );
        sync.dynamic.registries.insert(
            "minecraft:mob_effect".into(),
            vec![
                ("minecraft:speed".into(), None),
                ("minecraft:slowness".into(), None),
                ("minecraft:blindness".into(), None),
            ],
        );
        let mut lan = Lan::start_with(Arc::new(sync), config).unwrap();
        lan.shared.configuration_limits.lock().unwrap().prompt = prompt;
        if let Some(uuid) = online {
            assert!(
                lan.shared
                    .try_admit("127.0.0.1:41111".parse().unwrap(), uuid, "MockPlayer")
                    .is_none()
            );
        }
        let listener = Lan::bind(Some(std::net::Ipv4Addr::LOCALHOST.into()), 0).unwrap();
        let address = listener.local_addr().unwrap();
        lan.listen_on(listener, false).unwrap();
        let mut client = Connection::from_stream(TcpStream::connect(address).unwrap()).unwrap();
        client
            .reader
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client
            .send(
                &handshake::Serverbound::Intention(handshake::Intention {
                    protocol: PROTOCOL_VERSION,
                    host: "Offline.Example.Com".into(),
                    port: address.port(),
                    intent: handshake::LOGIN,
                })
                .encode(),
            )
            .unwrap();
        client
            .send(
                &login::Serverbound::Hello(login::ServerHello {
                    name: "MockPlayer".into(),
                    uuid: offline_uuid("MockPlayer"),
                })
                .encode(),
            )
            .unwrap();
        let (id, raw) = client.recv().unwrap();
        let login::Clientbound::Key(hello) = login::Clientbound::decode(id, &raw).unwrap() else {
            panic!("expected encrypted login challenge")
        };
        assert!(!hello.should_authenticate);
        let server_key = public_key_from_der(&hello.public_key).unwrap();
        let exchange = KeyExchange::generate().unwrap();
        let shared = exchange.agree(&server_key).unwrap();
        let client_der = exchange.public_key_der();
        let keys = SessionKeys::derive(
            &shared,
            SessionInfo {
                protocol: PROTOCOL_VERSION,
                salt: hello.salt,
                authentication_requested: hello.should_authenticate,
            },
            Peer {
                name: &hello.server_id,
                key_der: &hello.public_key,
            },
            Peer {
                name: "MockPlayer",
                key_der: &client_der,
            },
        );
        client
            .send(
                &login::Serverbound::Key(login::ClientKey {
                    client_key: client_der.to_vec(),
                    signature: keys.integrity_digest(),
                })
                .encode(),
            )
            .unwrap();
        let (id, raw) = client.recv().unwrap();
        let login::Clientbound::ApplyOptions(p) = login::Clientbound::decode(id, &raw).unwrap()
        else {
            panic!("expected encrypted login")
        };
        assert_ne!(p.options & OPTION_ENCRYPTION, 0);
        apply_connection_options(
            &mut client,
            p.options,
            None,
            Some(&keys),
            &login::Serverbound::OptionsApplied(Empty).encode(),
        )
        .unwrap();
        let mut threshold = None;
        loop {
            let (id, raw) = client.recv().unwrap();
            match login::Clientbound::decode(id, &raw).unwrap() {
                login::Clientbound::SetupCompression(p) => threshold = Some(p.threshold),
                login::Clientbound::LoginFinished(p) => {
                    assert_ne!(p.profile.uuid, offline_uuid("MockPlayer"));
                    if let Some(expected) = online {
                        assert_eq!(p.profile.uuid, expected);
                    }
                    apply_connection_options(
                        &mut client,
                        p.options,
                        threshold,
                        None,
                        &login::Serverbound::LoginAcknowledged(Empty).encode(),
                    )
                    .unwrap();
                    break;
                }
                packet => panic!("unexpected packet {packet:?}"),
            }
        }
        waiting_room(&mut client, online.is_none());
        assert_eq!(lan.shared.online(), usize::from(online.is_some()));
        assert!(lan.poll().is_empty());
        (lan, client)
    }

    fn read_configuration(client: &mut Connection) -> cfg::Clientbound {
        let (id, raw) = client.recv().unwrap();
        cfg::Clientbound::decode(id, &raw).unwrap()
    }

    fn read_play(client: &mut Connection) -> play::Clientbound {
        let (id, raw) = client.recv().unwrap();
        play::Clientbound::decode(id, &raw).unwrap()
    }

    fn accept_waiting_position(client: &mut Connection, teleport: i32) {
        let play::Clientbound::PlayerPosition(position) = read_play(client) else {
            panic!("expected the waiting position")
        };
        assert_eq!(position.teleport, teleport);
        assert_eq!(position.position, [0.5, 2048.0, 0.5]);
        assert_eq!(position.delta, [0.0; 3]);
        assert_eq!(position.relatives, 0);
        client
            .send(
                &play::Serverbound::AcceptTeleportation(play::AcceptTeleportation {
                    id: teleport,
                    x: 0.5,
                    y: 2048.0,
                    z: 0.5,
                    yaw: position.yaw,
                    pitch: position.pitch,
                })
                .encode(),
            )
            .unwrap();
    }

    fn waiting_room(client: &mut Connection, knows_core: bool) {
        assert!(matches!(
            read_configuration(client),
            cfg::Clientbound::UpdateEnabledFeatures(_)
        ));
        let cfg::Clientbound::SelectKnownPacks(mut offer) = read_configuration(client) else {
            panic!("expected waiting room packs")
        };
        assert_eq!(offer.packs.len(), 1);
        assert_eq!(offer.packs[0].id, "core");
        if !knows_core {
            offer.packs.clear();
        }
        client
            .send(&cfg::Serverbound::SelectKnownPacks(offer).encode())
            .unwrap();
        loop {
            match read_configuration(client) {
                cfg::Clientbound::RegistryData(_) => {}
                cfg::Clientbound::UpdateTags(_) => break,
                packet => panic!("unexpected configuration before login: {packet:?}"),
            }
        }
        assert!(matches!(
            read_configuration(client),
            cfg::Clientbound::FinishConfiguration(_)
        ));
        client
            .send(&cfg::Serverbound::FinishConfiguration(Empty).encode())
            .unwrap();

        // Match the complete temporary scene, including the absence of world
        // chunks and player data. The next packet must be the form.
        let play::Clientbound::Login(login) = read_play(client) else {
            panic!("expected a waiting room login")
        };
        assert_eq!(login.player_id, 1);
        assert_eq!(login.levels, ["pigeonauth:waiting"]);
        assert_eq!(login.spawn.dimension, "pigeonauth:waiting");
        assert_eq!(login.spawn.dimension_type, 1);
        assert_eq!(login.spawn.game_type, 2);
        assert!(login.spawn.last_death.is_none());
        let play::Clientbound::PlayerAbilities(abilities) = read_play(client) else {
            panic!("expected immobilization and invulnerability")
        };
        assert_eq!(abilities.flags, 7);
        assert_eq!(abilities.flying_speed, 0.0);
        assert_eq!(abilities.walking_speed, 0.0);
        let play::Clientbound::ContainerSetContent(content) = read_play(client) else {
            panic!("expected the empty player inventory")
        };
        assert_eq!(content.container, 0);
        assert_eq!(content.items.len(), 46);
        assert!(content.items.iter().all(Option::is_none));
        assert!(content.carried.is_none());
        let play::Clientbound::UpdateMobEffect(effect) = read_play(client) else {
            panic!("expected blindness")
        };
        assert_eq!((effect.id, effect.effect, effect.duration), (1, 2, -1));
        let play::Clientbound::SetChunkCacheCenter(center) = read_play(client) else {
            panic!("expected an isolated chunk center")
        };
        assert_eq!((center.x, center.z), (0, 0));
        accept_waiting_position(client, 1);
        assert!(matches!(
            read_play(client),
            play::Clientbound::GameEvent(play::GameEvent { event: 13, .. })
        ));
        client
            .send(&play::Serverbound::PlayerLoaded(Empty).encode())
            .unwrap();
    }

    fn submit(client: &mut Connection, password: &str) {
        client
            .send(
                &play::Serverbound::CustomClickAction(cfg::CustomClickAction {
                    id: SUBMIT.into(),
                    payload: Some(Tag::compound([("password", string(password))])),
                })
                .encode(),
            )
            .unwrap();
    }

    #[test]
    fn timeout_and_denial_never_release_the_existing_players_slot() {
        for timeout in [false, true] {
            let backend = TcpListener::bind("127.0.0.1:0").unwrap();
            let auth = fixture_auth(&backend);
            let owner = 0x40000000000000000002u128;
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    backend.set_nonblocking(true).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(8);
                    let (mut stream, request) = service_request(&backend, deadline);
                    assert_eq!(request["action"], "begin");
                    service_reply(
                        &mut stream,
                        serde_json::json!({"status":"login", "uuid":format!("{owner:032x}")}),
                    );
                    if !timeout {
                        let (mut stream, request) = service_request(&backend, deadline);
                        assert_eq!(request["action"], "verify");
                        service_reply(&mut stream, serde_json::json!({"status":"denied"}));
                    }
                });
                let (lan, mut client) = connect(
                    auth,
                    Some(owner),
                    if timeout {
                        Duration::from_millis(500)
                    } else {
                        LOGIN_LIMIT
                    },
                );
                assert!(matches!(
                    read_play(&mut client),
                    play::Clientbound::ShowDialog(_)
                ));
                if !timeout {
                    // Ordinary client updates and digging never reach the world. A
                    // move receives only a correction to the isolated position.
                    for packet in [
                        play::Serverbound::ClientInformation(cfg::ClientInformation::new(8)),
                        play::Serverbound::ClientTickEnd(Empty),
                        play::Serverbound::PlayerAction(play::PlayerAction {
                            action: 0,
                            pos: [0, 64, 0],
                            direction: 1,
                            sequence: 7,
                        }),
                        play::Serverbound::MovePlayerPos(play::MovePlayerPos {
                            x: 8.5,
                            y: 2048.0,
                            z: 0.5,
                            flags: 0,
                        }),
                    ] {
                        client.send(&packet.encode()).unwrap();
                    }
                    accept_waiting_position(&mut client, 2);
                    assert_eq!(lan.shared.online(), 1);
                    assert!(lan.poll().is_empty());
                    submit(&mut client, "denied-password");
                }
                match client.recv() {
                    Ok((id, raw)) => assert!(matches!(
                        play::Clientbound::decode(id, &raw).unwrap(),
                        play::Clientbound::Disconnect(_)
                    )),
                    Err(_) => assert!(timeout),
                }
                assert_eq!(lan.shared.online(), 1);
                assert!(lan.poll().is_empty());
            });
        }
    }

    #[test]
    fn waiting_room_keep_alives_require_matching_replies_and_never_renew_login() {
        enum Reply {
            Echo,
            Silent,
            WrongId,
            PrematureReconfiguration,
        }
        for reply in [
            Reply::Echo,
            Reply::Silent,
            Reply::WrongId,
            Reply::PrematureReconfiguration,
        ] {
            let backend = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut auth = fixture_auth(&backend);
            auth.login_keep_alive = Duration::from_millis(200);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    backend.set_nonblocking(true).unwrap();
                    let (mut stream, request) =
                        service_request(&backend, Instant::now() + Duration::from_secs(8));
                    assert_eq!(request["action"], "begin");
                    service_reply(
                        &mut stream,
                        serde_json::json!({"status":"login", "uuid":request["uuid"]}),
                    );
                });
                let (lan, mut client) = connect(auth, None, Duration::from_millis(950));
                assert!(matches!(
                    read_play(&mut client),
                    play::Clientbound::ShowDialog(_)
                ));
                let mut pings = 0;
                loop {
                    let (id, raw) = match client.recv() {
                        Ok(packet) => packet,
                        // The configuration watchdog may close the socket
                        // before the server can send its timeout message.
                        Err(e) if matches!(reply, Reply::Echo) && !e.is_timed_out() => break,
                        Err(e) => panic!("waiting for keep-alive or disconnect: {e}"),
                    };
                    match play::Clientbound::decode(id, &raw).unwrap() {
                        play::Clientbound::KeepAlive(ping) => {
                            pings += 1;
                            assert!(pings <= 4, "login deadline was renewed");
                            let packet = match reply {
                                Reply::Echo => play::Serverbound::KeepAlive(ping),
                                Reply::Silent => continue,
                                Reply::WrongId => {
                                    play::Serverbound::KeepAlive(cfg::KeepAlive { id: ping.id + 1 })
                                }
                                Reply::PrematureReconfiguration => {
                                    play::Serverbound::ConfigurationAcknowledged(Empty)
                                }
                            };
                            client.send(&packet.encode()).unwrap();
                        }
                        play::Clientbound::Disconnect(d) => {
                            let expected = match reply {
                                Reply::Echo | Reply::Silent => TIMEOUT,
                                Reply::WrongId | Reply::PrematureReconfiguration => RETRY,
                            };
                            assert_eq!(d.reason, expected.tag());
                            break;
                        }
                        _ => panic!("unexpected play data before login"),
                    }
                }
                match reply {
                    Reply::Echo => assert!(pings >= 2),
                    _ => assert_eq!(pings, 1),
                }
                assert_eq!(lan.shared.online(), 0);
                assert!(lan.poll().is_empty());
            });
        }
    }

    #[test]
    fn malformed_or_substituted_registration_id_is_not_accepted() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        let auth = fixture_auth(&backend);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                backend.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(8);
                for uuid in [
                    "+1",
                    "00000000000000000000000000000000",
                    "00000000000040000000000000000002",
                ] {
                    let (mut stream, request) = service_request(&backend, deadline);
                    assert_eq!(request["action"], "begin");
                    service_reply(
                        &mut stream,
                        serde_json::json!({"status":"register", "uuid":uuid}),
                    );
                }
            });
            for _ in 0..3 {
                assert!(begin(&auth, "MockPlayer", "127.0.0.1:41111".parse().unwrap()).is_err());
            }
        });
    }

    #[test]
    fn neither_five_failed_submissions_nor_a_service_limit_allows_world_entry() {
        for (form, action, status, attempts) in [
            ("register", "register", "bad_format", 5),
            ("login", "verify", "bad_password", 5),
            ("login", "verify", "busy", 1),
        ] {
            let backend = TcpListener::bind("127.0.0.1:0").unwrap();
            backend.set_nonblocking(true).unwrap();
            let auth = fixture_auth(&backend);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let deadline = Instant::now() + Duration::from_secs(6);
                    let (mut stream, request) = service_request(&backend, deadline);
                    service_reply(
                        &mut stream,
                        serde_json::json!({"status":form, "uuid":request["uuid"]}),
                    );
                    for _ in 0..attempts {
                        let (mut stream, request) = service_request(&backend, deadline);
                        assert_eq!(request["action"], action);
                        service_reply(&mut stream, serde_json::json!({"status":status}));
                    }
                });
                let (lan, mut client) = connect(auth, None, LOGIN_LIMIT);
                for _ in 0..attempts {
                    assert!(matches!(
                        read_play(&mut client),
                        play::Clientbound::ShowDialog(_)
                    ));
                    submit(&mut client, "test-password");
                }
                let play::Clientbound::Disconnect(disconnect) = read_play(&mut client) else {
                    panic!("submission limit must disconnect the waiting player");
                };
                assert_eq!(
                    disconnect.reason.get("translate"),
                    Some(&string("pigeonauth.busy"))
                );
                assert_eq!(lan.shared.online(), 0);
                assert!(lan.poll().is_empty());
            });
        }
    }

    #[test]
    fn offline_player_stays_out_of_the_world_until_register_then_login() {
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut auth = fixture_auth(&backend);
        auth.login_keep_alive = Duration::from_millis(300);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                backend.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                // Registration succeeds on the last attempt. The player must
                // still see the login dialog and authenticate separately.
                for i in 0..9 {
                    let (mut stream, request) = service_request(&backend, deadline);
                    let result = match i {
                        0 => {
                            assert_eq!(request["action"], "begin");
                            serde_json::json!({"status":"register", "uuid":request["uuid"]})
                        }
                        1 => {
                            assert_eq!(request["action"], "register");
                            stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                            continue;
                        }
                        2..=4 => {
                            assert_eq!(request["action"], "register");
                            assert_eq!(request["password"], "short");
                            serde_json::json!({"status":"bad_format"})
                        }
                        5 => {
                            assert_eq!(request["action"], "register");
                            serde_json::json!({"status":"login", "uuid":request["uuid"]})
                        }
                        6 => {
                            assert_eq!(request["action"], "verify");
                            stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                            continue;
                        }
                        _ => {
                            assert_eq!(request["action"], "verify");
                            let status = if request["password"] == "my-test-password" {
                                "ready"
                            } else {
                                "bad_password"
                            };
                            serde_json::json!({"status":status})
                        }
                    };
                    service_reply(&mut stream, result);
                }
            });
            let (lan, mut client) = connect(auth, None, LOGIN_LIMIT);
            let read = |client: &mut Connection| loop {
                match read_play(client) {
                    play::Clientbound::KeepAlive(ping) => client
                        .send(&play::Serverbound::KeepAlive(ping).encode())
                        .unwrap(),
                    packet => break packet,
                }
            };
            for (password, expected_title, expected_message) in [
                (
                    "my-test-password",
                    "pigeonauth.register",
                    "pigeonauth.password_format",
                ),
                ("short", "pigeonauth.register", "pigeonauth.unavailable"),
                ("short", "pigeonauth.register", "pigeonauth.password_format"),
                ("short", "pigeonauth.register", "pigeonauth.password_format"),
                (
                    "my-test-password",
                    "pigeonauth.register",
                    "pigeonauth.password_format",
                ),
                (
                    "my-test-password",
                    "pigeonauth.login",
                    "pigeonauth.registered",
                ),
                (
                    "bad-test-password",
                    "pigeonauth.login",
                    "pigeonauth.unavailable",
                ),
                (
                    "my-test-password",
                    "pigeonauth.login",
                    "pigeonauth.wrong_password",
                ),
            ] {
                let play::Clientbound::ShowDialog(play::ShowDialog {
                    dialog: play::DialogHolder::Direct(form),
                }) = read(&mut client)
                else {
                    panic!("expected a dialog before any world data")
                };
                let dialog = crate::dialog::Dialog::parse(&form).expect("valid client dialog");
                assert_eq!(dialog.inputs.len(), 1);
                assert!(!dialog.can_close_with_escape);
                assert_eq!(
                    dialog.after_action,
                    crate::dialog::AfterAction::WaitForResponse
                );
                assert_eq!(
                    form.get("title").unwrap().get("translate"),
                    Some(&string(expected_title))
                );
                assert_eq!(
                    form.get("body")
                        .unwrap()
                        .get("contents")
                        .unwrap()
                        .get("translate"),
                    Some(&string(expected_message))
                );
                assert_eq!(lan.shared.online(), 0);
                assert!(lan.poll().is_empty());
                if matches!(
                    expected_message,
                    "pigeonauth.password_format" | "pigeonauth.registered"
                ) {
                    // The player pauses to enter a password. The ping is
                    // neither a login attempt nor a deferred mod packet.
                    let play::Clientbound::KeepAlive(ping) = read_play(&mut client) else {
                        panic!("expected a keep-alive while waiting for input")
                    };
                    client
                        .send(&play::Serverbound::KeepAlive(ping).encode())
                        .unwrap();
                }
                submit(&mut client, password);
            }
            assert!(matches!(
                read(&mut client),
                play::Clientbound::ClearDialog(_)
            ));
            assert!(matches!(
                read(&mut client),
                play::Clientbound::StartConfiguration(_)
            ));
            assert_eq!(lan.shared.online(), 0);
            assert!(lan.poll().is_empty());
            client
                .send(&play::Serverbound::ConfigurationAcknowledged(Empty).encode())
                .unwrap();
            loop {
                match read_configuration(&mut client) {
                    cfg::Clientbound::KeepAlive(ping) => client
                        .send(&cfg::Serverbound::KeepAlive(ping).encode())
                        .unwrap(),
                    cfg::Clientbound::SelectKnownPacks(p) => client
                        .send(&cfg::Serverbound::SelectKnownPacks(p).encode())
                        .unwrap(),
                    cfg::Clientbound::FinishConfiguration(_) => {
                        client
                            .send(&cfg::Serverbound::FinishConfiguration(Empty).encode())
                            .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            assert_eq!(lan.shared.online(), 1);
        });
    }
    /// Exercise both configuration passes over the actual Horizon client
    /// transport, including its one-time brand and information packets.
    #[test]
    #[ignore = "daily"]
    fn a_client_with_prepared_registries_leaves_the_login_scene_before_joining() {
        prepared_client_login(false);
        crate::raw_payloads::test_support::with_peer(|_| prepared_client_login(true));
    }

    fn prepared_client_login(required: bool) {
        use crate::{
            lan::NetEvent,
            net::{Event, Session},
            raw_payloads::test_support::CHANNEL,
        };
        use horizon_protocol::{attachment_sync, payload_negotiation::Phase};
        use horizon_world::{loot::PackOverlay, native_load_context::DataLoadOrigin};
        use play::{Clientbound as C, Serverbound as S};

        let root = std::env::var_os("HORIZON_TEST_RESOURCES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../.local/horizon-client")
                    .join(horizon_core::VANILLA_VERSION)
            });
        let overlay = &PackOverlay::NONE;
        let defaults = horizon_world::item_defaults::read(&root).unwrap();
        let sources = crate::test_resources::server_sources(&root, overlay);
        let sync = SyncData::load(&root, overlay, &defaults, &sources).unwrap();
        let blindness = sync
            .id("minecraft:mob_effect", "minecraft:blindness")
            .unwrap();
        let data = crate::test_resources::item_data(&root, DataLoadOrigin::ClientPreload).unwrap();
        let backend = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut auth = fixture_auth(&backend);
        auth.host = "127.0.0.1".into();
        let mut lan = Lan::start_with(
            Arc::new(sync),
            NetConfig {
                online: Some(Arc::new(OnlineMode::generate(false).unwrap())),
                pigeon_auth: Some(Arc::new(auth)),
                listen: false,
                ..NetConfig::loopback(0, "Private".into(), 8)
            },
        )
        .unwrap();
        let listener = Lan::bind(Some(std::net::Ipv4Addr::LOCALHOST.into()), 0).unwrap();
        let address = listener.local_addr().unwrap();
        lan.listen_on(listener, false).unwrap();
        std::thread::scope(|scope| {
            let deadline = Instant::now() + Duration::from_secs(25);
            scope.spawn(move || {
                backend.set_nonblocking(true).unwrap();
                for action in ["begin", "register", "verify"] {
                    let (mut stream, request) = service_request(&backend, deadline);
                    assert_eq!(request["action"], action);
                    let status = match action {
                        "begin" => "register",
                        "register" => "login",
                        _ => "ready",
                    };
                    service_reply(
                        &mut stream,
                        serde_json::json!({"status":status, "uuid":request["uuid"]}),
                    );
                }
            });
            let client = Session::connect(
                &address.to_string(),
                "MockPlayer",
                None,
                cfg::ClientInformation::new(7),
                Default::default(),
                data,
            );
            for local in [&lan.shared.payload_local, &client.payload_transport().local] {
                assert_eq!(
                    local.manifest.entries().iter().any(|entry| {
                        entry.id() == CHANNEL && entry.phase() == Phase::Play && !entry.optional()
                    }),
                    required
                );
            }
            let mut forms = Vec::new();
            let mut blinded = false;
            let mut reconfiguring = false;
            let mut reconfigured = false;
            let mut admitted = None;
            let mut empty = false;
            let mut loaded = false;
            while !reconfigured || admitted.is_none() {
                assert!(
                    Instant::now() < deadline,
                    "client stalled, forms={forms:?}, loaded={loaded}, reconfiguring={reconfiguring}"
                );
                for receipt in client.poll() {
                    let (event, _credit) = receipt.into_parts();
                    match event {
                        Event::Packet(packet) => match *packet {
                            C::Login(login) => assert_eq!(login.levels, ["pigeonauth:waiting"]),
                            C::ContainerSetContent(content) => {
                                assert_eq!(content.items.len(), 46);
                                empty = content.items.iter().all(Option::is_none)
                                    && content.carried.is_none();
                            }
                            C::UpdateMobEffect(effect) => {
                                assert_eq!((effect.effect, effect.duration), (blindness, -1));
                                blinded = true;
                            }
                            C::PlayerPosition(p) => {
                                let [x, y, z] = p.position;
                                client.send(S::AcceptTeleportation(play::AcceptTeleportation {
                                    id: p.teleport,
                                    x,
                                    y,
                                    z,
                                    yaw: p.yaw,
                                    pitch: p.pitch,
                                }));
                            }
                            C::GameEvent(p) if p.event == 13 => {
                                assert!(empty && blinded);
                                loaded = true;
                                client.send(S::PlayerLoaded(Empty));
                            }
                            C::ShowDialog(play::ShowDialog {
                                dialog: play::DialogHolder::Direct(tag),
                            }) => {
                                assert!(loaded && empty && blinded);
                                assert_eq!(lan.shared.online(), 0);
                                assert!(lan.poll().is_empty());
                                let epoch = client.payload_transport().epoch().unwrap();
                                assert!(
                                    !epoch
                                        .peer
                                        .engine_receives(Phase::Play, attachment_sync::CHANNEL)
                                );
                                if required {
                                    assert!(
                                        epoch.peer.send_refusal(Phase::Play, CHANNEL).is_none()
                                    );
                                }
                                let title = tag.get("title").unwrap().get("translate").unwrap();
                                forms.push(title.clone());
                                // The client only sends changes, including while it
                                // is in the private scene. The latest setting wins.
                                client.send(S::ClientInformation(cfg::ClientInformation::new(
                                    if forms.len() == 1 { 5 } else { 9 },
                                )));
                                client.send_custom_click(
                                    SUBMIT,
                                    Some(Tag::compound([("password", string("fixture-only"))])),
                                );
                            }
                            C::LevelChunkWithLight(_) => panic!("terrain before login"),
                            _ => {}
                        },
                        Event::Reconfiguring => {
                            assert_eq!(
                                forms,
                                [string("pigeonauth.register"), string("pigeonauth.login")]
                            );
                            reconfiguring = true;
                        }
                        Event::Reconfigured(_, registries) => {
                            assert!(reconfiguring);
                            assert!(
                                registries
                                    .registries
                                    .contains_key("minecraft:dimension_type")
                            );
                            reconfigured = true;
                        }
                        Event::Disconnected { reason, .. } | Event::DecodeError(reason) => {
                            panic!("{reason}")
                        }
                        _ => {}
                    }
                }
                for receipt in lan.poll() {
                    if let NetEvent::Joined(player) = receipt.into_parts().0 {
                        assert_eq!(forms.len(), 2);
                        assert_eq!(player.brand, "horizon");
                        assert_eq!(player.name, "MockPlayer");
                        assert_eq!(player.info.view_distance, 9);
                        assert!(admitted.replace(player).is_none());
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(lan.shared.online(), 1);
            let epoch = client.payload_transport().epoch().unwrap();
            assert!(
                epoch
                    .peer
                    .engine_receives(Phase::Play, attachment_sync::CHANNEL)
            );
            if required {
                let player = admitted.unwrap();
                let server = player.sender.payload_transport().epoch().unwrap();
                assert!(server.peer.receiver(Phase::Play, CHANNEL).is_ok());
            }
        });
    }
}
