//! PigeonAuth settings shared by the supervisor and the dedicated engine.
//! Credentials come from the process environment only. They never enter server.toml or the API.
use std::{
    ffi::OsString,
    net::{IpAddr, SocketAddr},
    path::Path,
};

const URL_ENV: &str = "HORIZON_PIGEONAUTH_URL";
const HOST_ENV: &str = "HORIZON_PIGEONAUTH_OFFLINE_HOST";
const KEY_ENV: &str = "HORIZON_PIGEONAUTH_KEY";

// Deliberately neither Debug nor Serialize.
pub struct Settings {
    pub host: String,
    pub origin: String,
    pub key: String,
}

impl Settings {
    pub fn from_env(dir: &Path, online: bool, forwarding: bool) -> Result<Option<Self>, String> {
        Self::load(
            online,
            forwarding,
            || dir.join("forwarding.secret").try_exists(),
            |name| std::env::var_os(name),
        )
    }

    fn load(
        online: bool,
        forwarding: bool,
        has_secret: impl FnOnce() -> std::io::Result<bool>,
        get: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, String> {
        if [URL_ENV, HOST_ENV, KEY_ENV]
            .iter()
            .all(|name| get(name).is_none())
        {
            return Ok(None);
        }
        if forwarding || has_secret().map_err(|e| format!("forwarding.secret: {e}"))? {
            return Err("PigeonAuth requires direct logins without [proxy], [transfer] or forwarding.secret".into());
        }
        let var = |name| {
            get(name)
                .and_then(|value| value.into_string().ok())
                .ok_or_else(|| format!("PigeonAuth requires {name}"))
        };
        let url = var(URL_ENV)?;
        let address: SocketAddr = url
            .strip_prefix("http://")
            .and_then(|addr| addr.parse().ok())
            .filter(|address: &SocketAddr| address.ip().is_loopback() && address.port() != 0)
            .ok_or_else(|| {
                format!("{URL_ENV} requires a loopback HTTP origin with an explicit port")
            })?;
        let host = var(HOST_ENV)?;
        let host = host.strip_suffix('.').unwrap_or(&host).to_ascii_lowercase();
        if !host.contains('.')
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || host.len() > 253
            || host.parse::<IpAddr>().is_ok()
        {
            return Err(format!("{HOST_ENV} requires a distinct DNS hostname"));
        }
        let key = var(KEY_ENV)?;
        if key.len() < 32 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "{KEY_ENV} requires at least 32 printable ASCII characters without spaces"
            ));
        }
        if !online {
            return Err(
                "PigeonAuth requires online-mode=true for the verified Minecraft login route"
                    .into(),
            );
        }
        Ok(Some(Self {
            host,
            origin: format!("http://{address}"),
            key,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "http://127.0.0.1:38721";
    const HOST: &str = "Offline.Example.Org.";
    const KEY: &str = "test-local-key-00-test-local-key-01";

    #[test]
    fn disabled_is_vanilla_and_partial_configs_fail_closed() {
        assert!(
            Settings::load(false, true, || panic!(), |_| None)
                .unwrap()
                .is_none()
        );
        let values = [(URL_ENV, ORIGIN), (HOST_ENV, HOST), (KEY_ENV, KEY)];
        let read = |name: &str| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, s)| OsString::from(s))
        };
        for (key, _) in values {
            let err = Settings::load(
                true,
                false,
                || Ok(false),
                |n| if n == key { None } else { read(n) },
            )
            .err()
            .unwrap();
            assert!(err.contains(key) && !err.contains(KEY));
        }
        for (online, proxy, secret) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            assert!(Settings::load(online, proxy, || Ok(secret), read).is_err());
        }
        let settings = Settings::load(true, false, || Ok(false), read)
            .unwrap()
            .unwrap();
        assert_eq!(settings.origin, ORIGIN);
        assert_eq!(settings.host, "offline.example.org");
    }

    #[test]
    fn only_loopback_ports_dns_names_and_printable_keys_are_allowed() {
        let load = |url: &str, host: &str, key: &str| {
            Settings::load(
                true,
                false,
                || Ok(false),
                |name| {
                    Some(
                        match name {
                            URL_ENV => url,
                            HOST_ENV => host,
                            KEY_ENV => key,
                            _ => unreachable!(),
                        }
                        .into(),
                    )
                },
            )
        };
        for url in [
            "http://127.0.0.1:0",
            "https://127.0.0.1:1",
            "http://10.0.0.1:88",
            "http://localhost:38721",
            "http://127.0.0.1:1/path",
            "http://127.0.0.1:3@foreign.test",
        ] {
            assert!(load(url, HOST, KEY).is_err());
        }
        for host in [
            "",
            "localhost",
            "offline..example",
            "offline.test..",
            "a.-test",
            "a+.test",
            "a.test:25565",
            "127.0.0.1",
            "a.test/foo",
        ] {
            assert!(load(ORIGIN, host, KEY).is_err());
        }
        for key in ["", "short", &format!("{KEY} "), &format!("{KEY}\n")] {
            assert!(load(ORIGIN, HOST, key).is_err());
        }
        assert!(load("http://[::1]:38721", HOST, KEY).unwrap().is_some());
    }
}
