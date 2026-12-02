//! HTTP setup for the official discovery, profiles and session services.
use std::time::Duration;

/// Select the proxy for this request. Local service overrides and unrelated HTTP
/// clients keep their existing routing. A proxied request uses the normal TLS
/// verifier and stays on the selected host.
pub fn agent(address: &str, user_agent: &str) -> ureq::Agent {
    let proxy = proxy_setting(address, |name| std::env::var(name).ok());
    build(user_agent, proxy.as_deref())
}

fn proxy_setting(address: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?.trim_end_matches('.');
    if url.scheme() != "https"
        || !["minecraftservices.com", "mojang.com"]
            .iter()
            .any(|domain| matches_domain(host, domain))
    {
        return None;
    }
    let bypass = env("NO_PROXY").or_else(|| env("no_proxy"));
    if bypass.is_some_and(|list| {
        list.split(',').any(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            if entry == "*" {
                return true;
            }
            let (domain, port) = match entry.rsplit_once(':') {
                Some((domain, port)) => (domain, port.parse::<u16>().ok()),
                None => (entry.as_str(), None),
            };
            if entry.contains(':') && port != url.port_or_known_default() {
                return false;
            }
            let domain = domain.trim_start_matches("*.").trim_matches('.');
            matches_domain(host, domain)
        })
    }) {
        return None;
    }
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .filter_map(|name| env(name))
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
}

fn matches_domain(host: &str, domain: &str) -> bool {
    !domain.is_empty()
        && (host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|head| head.ends_with('.')))
}

fn build(user_agent: &str, proxy: Option<&str>) -> ureq::Agent {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(user_agent)
        .try_proxy_from_env(false);
    match proxy.and_then(|spec| ureq::Proxy::new(spec).ok()) {
        Some(proxy) => agent.proxy(proxy).https_only(true).redirects(0).build(),
        None => agent.build(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, ErrorKind, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn proxy_selection_stays_with_official_tls_and_respects_bypass() {
        const SESSION: &str = "https://sessionserver.mojang.com/session/minecraft/join";
        const PROXY: &str = "http://127.0.0.1:45678";
        let settings = |address, value: &[(&str, &str)]| {
            proxy_setting(address, |name| {
                value
                    .iter()
                    .find_map(|(key, value)| (*key == name).then(|| (*value).to_owned()))
            })
        };
        let explicit = [("HTTPS_PROXY", PROXY), ("ALL_PROXY", "http://fallback:88")];
        assert_eq!(settings(SESSION, &explicit).as_deref(), Some(PROXY));
        assert_eq!(
            settings(SESSION, &[("https_proxy", PROXY)]).as_deref(),
            Some(PROXY)
        );
        assert_eq!(
            settings(SESSION, &[("ALL_PROXY", PROXY)]).as_deref(),
            Some(PROXY)
        );
        assert_eq!(settings(SESSION, &[]), None);
        for address in [
            "http://sessionserver.mojang.com/",
            "https://notmojang.com/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://localhost./",
        ] {
            assert_eq!(settings(address, &explicit), None, "{address}");
        }
        for bypass in [
            "*",
            ".mojang.com",
            "elsewhere.test, sessionserver.mojang.com:443",
            "*.mojang.com",
        ] {
            assert_eq!(
                settings(SESSION, &[("HTTPS_PROXY", PROXY), ("NO_PROXY", bypass)]),
                None,
                "{bypass}"
            );
        }
        assert_eq!(
            settings(
                SESSION,
                &[("HTTPS_PROXY", PROXY), ("no_proxy", "mojang.com:8443")]
            )
            .as_deref(),
            Some(PROXY)
        );
    }

    #[test]
    fn official_requests_use_connect_to_keep_credentials_inside_tls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let response = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("the CONNECT request did not reach the proxy: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(
                request.trim_end(),
                "CONNECT sessionserver.mojang.com:443 HTTP/1.1"
            );
            // Stop before any TLS request reaches the proxy.
            stream
                .write_all(b"HTTP/1.1 502 Test\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let agent = build("Horizon test", Some(&proxy));
        assert!(
            agent
                .get("https://sessionserver.mojang.com/")
                .call()
                .is_err()
        );
        response.join().unwrap();
    }
}
