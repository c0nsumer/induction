//! Who may write through the web server: uploads, fetches, and saved
//! layers. There is one user, so there is one passphrase, and no accounts.
//! Looking at the map is never gated.
//!
//! The mode is set once, when the server starts. `serve --write-access`
//! chooses it, or with `auto` (the default) it's worked out:
//!
//! - `passphrase`: `INDUCTION_PASSPHRASE` is set. A write needs
//!   `Authorization: Bearer <passphrase>`. After a wrong one, every attempt
//!   is refused until a wait has passed. The wait doubles with each wrong
//!   attempt, up to `MAX_WAIT`.
//! - `open`: no passphrase, and the server listens on a loopback address
//!   only. Writes need nothing, but must come from a page on a loopback
//!   address, so that another web site can't write through the browser.
//! - `off`: no passphrase, and the server can be reached from elsewhere.
//!   Writes are refused.
//!
//! Chosen, `passphrase` needs `INDUCTION_PASSPHRASE`, and `off` refuses
//! writes whatever is set. Chosen `open` takes writes on any address, for a
//! server behind something else which controls access (eg: a proxy with its
//! own login). It still refuses a write which another web site makes a
//! browser send: see [`from_same_site`].

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, header};
use sha2::{Digest, Sha256};

/// The environment variable which holds the passphrase.
pub const PASSPHRASE_VARIABLE: &str = "INDUCTION_PASSPHRASE";

/// The wait after the first wrong passphrase.
const FIRST_WAIT: Duration = Duration::from_secs(1);
/// The longest wait, however many wrong passphrases there were.
const MAX_WAIT: Duration = Duration::from_secs(5 * 60);

/// `serve --write-access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum WriteAccessChoice {
    /// `passphrase` if INDUCTION_PASSPHRASE is set, else `open` when
    /// listening on localhost only, and `off` when not.
    #[default]
    Auto,
    /// Writes need INDUCTION_PASSPHRASE.
    Passphrase,
    /// Writes need nothing, on any address.
    Open,
    /// No writes through the web, even with a passphrase set.
    Off,
}

#[derive(Clone)]
pub enum WriteAccess {
    Passphrase(Arc<Passphrase>),
    /// Worked out: no passphrase, and listening on a loopback address.
    Open,
    /// Worked out: no passphrase, and listening on more than a loopback
    /// address.
    Off,
    /// Chosen with `--write-access open`.
    OpenChosen,
    /// Chosen with `--write-access off`.
    OffChosen,
}

pub struct Passphrase {
    /// Whether it was chosen with `--write-access passphrase`, rather than
    /// worked out. Only the log says which.
    chosen: bool,
    /// The passphrase is compared by its hash, so that the comparison takes
    /// the same time whatever its length, and wherever a guess goes wrong.
    digest: [u8; 32],
    attempts: Mutex<Attempts>,
}

/// Why a write was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Mode `off`.
    Off,
    /// No `Authorization` header. Not counted as a wrong passphrase.
    NoPassphrase,
    /// An `Authorization` header which isn't `Bearer <something>`. Not
    /// counted either.
    Malformed,
    /// A wrong passphrase. The next attempt waits this long.
    Wrong(Duration),
    /// An attempt during the wait after a wrong passphrase, with how much
    /// of the wait is left. It isn't checked, and doesn't add to the wait.
    Waiting(Duration),
    /// Mode `open`, but the request came from a page which isn't on a
    /// loopback address.
    OtherSite,
    /// Chosen with `--write-access off`.
    OffChosen,
    /// Chosen `open`, but the request came from a page on another site.
    CrossSite,
}

impl WriteAccess {
    /// The mode for a server listening on `listen`, with `passphrase` from
    /// the environment. An empty passphrase is no passphrase.
    pub fn new(passphrase: Option<&str>, listen: SocketAddr) -> Self {
        match given(passphrase) {
            Some(passphrase) => WriteAccess::passphrase(passphrase, false),
            None if listen.ip().to_canonical().is_loopback() => WriteAccess::Open,
            None => WriteAccess::Off,
        }
    }

    /// The mode `choice` asks for. `Auto` is [`WriteAccess::new`]. A choice
    /// which can't be kept is an error, never a fallback to another mode.
    pub fn choose(
        choice: WriteAccessChoice,
        passphrase: Option<&str>,
        listen: SocketAddr,
    ) -> anyhow::Result<Self> {
        Ok(match (choice, given(passphrase)) {
            (WriteAccessChoice::Auto, _) => WriteAccess::new(passphrase, listen),
            (WriteAccessChoice::Passphrase, Some(passphrase)) => {
                WriteAccess::passphrase(passphrase, true)
            }
            (WriteAccessChoice::Passphrase, None) => anyhow::bail!(
                "--write-access passphrase needs a passphrase, and {PASSPHRASE_VARIABLE} is \
                 not set (or is empty). Set it where the server runs"
            ),
            (WriteAccessChoice::Open, None) => WriteAccess::OpenChosen,
            (WriteAccessChoice::Open, Some(_)) => anyhow::bail!(
                "--write-access open takes writes without a passphrase, but \
                 {PASSPHRASE_VARIABLE} is set too. Those ask for two different things. \
                 Unset {PASSPHRASE_VARIABLE}, or use --write-access passphrase"
            ),
            (WriteAccessChoice::Off, _) => WriteAccess::OffChosen,
        })
    }

    fn passphrase(passphrase: &str, chosen: bool) -> Self {
        WriteAccess::Passphrase(Arc::new(Passphrase {
            chosen,
            digest: Sha256::digest(passphrase.as_bytes()).into(),
            attempts: Mutex::default(),
        }))
    }

    /// `passphrase`, `open`, or `off`, as the web page is told. Whether the
    /// mode was chosen or worked out is nothing to the page.
    pub fn name(&self) -> &'static str {
        match self {
            WriteAccess::Passphrase(_) => "passphrase",
            WriteAccess::Open | WriteAccess::OpenChosen => "open",
            WriteAccess::Off | WriteAccess::OffChosen => "off",
        }
    }

    /// Whether writes need nothing from any address, which deserves a
    /// warning in the log.
    pub fn is_open_to_all(&self) -> bool {
        matches!(self, WriteAccess::OpenChosen)
    }

    /// One line for the log at startup: the mode, and why.
    pub fn describe(&self) -> String {
        match self {
            WriteAccess::Passphrase(passphrase) => format!(
                "write access: passphrase, {}. Uploads, fetches, and shared layers need \
                 {PASSPHRASE_VARIABLE}",
                if passphrase.chosen {
                    "chosen with --write-access"
                } else {
                    "as the passphrase is set"
                }
            ),
            WriteAccess::Open => format!(
                "write access: open, as {PASSPHRASE_VARIABLE} is not set and the server only \
                 listens on a loopback address"
            ),
            WriteAccess::Off => format!(
                "write access: off, as {PASSPHRASE_VARIABLE} is not set and the server listens \
                 on more than a loopback address. Uploads, fetches, and shared layers are \
                 refused until it's set"
            ),
            WriteAccess::OpenChosen => "write access: open, chosen with --write-access. \
                 Uploads, fetches, and shared layers need no passphrase, from any address. \
                 Only use this behind something which controls who gets in, such as a proxy \
                 with its own login"
                .to_owned(),
            WriteAccess::OffChosen => "write access: off, chosen with --write-access. \
                 Uploads, fetches, and shared layers are refused"
                .to_owned(),
        }
    }

    /// Whether the request with `headers` may write.
    pub fn check(&self, headers: &HeaderMap) -> Result<(), Refused> {
        self.check_at(headers, Instant::now())
    }

    /// As [`WriteAccess::check`], at the time `now`.
    pub fn check_at(&self, headers: &HeaderMap, now: Instant) -> Result<(), Refused> {
        match self {
            WriteAccess::Off => Err(Refused::Off),
            WriteAccess::OffChosen => Err(Refused::OffChosen),
            WriteAccess::Open if from_loopback_page(headers) => Ok(()),
            WriteAccess::Open => Err(Refused::OtherSite),
            WriteAccess::OpenChosen if from_same_site(headers) => Ok(()),
            WriteAccess::OpenChosen => Err(Refused::CrossSite),
            WriteAccess::Passphrase(passphrase) => {
                let Some(value) = headers.get(header::AUTHORIZATION) else {
                    return Err(Refused::NoPassphrase);
                };
                let guess = bearer_token(value.as_bytes()).ok_or(Refused::Malformed)?;
                passphrase.try_guess(guess, now)
            }
        }
    }
}

impl Passphrase {
    fn try_guess(&self, guess: &[u8], now: Instant) -> Result<(), Refused> {
        // Held from the wait check to the count, so that guesses sent at the
        // same moment don't all get past the wait.
        let mut attempts = self.attempts.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(left) = attempts.waiting(now) {
            return Err(Refused::Waiting(left));
        }
        if same_digest(&Sha256::digest(guess).into(), &self.digest) {
            attempts.right();
            Ok(())
        } else {
            Err(Refused::Wrong(attempts.wrong(now)))
        }
    }
}

/// A passphrase which is set and not empty.
fn given(passphrase: Option<&str>) -> Option<&str> {
    passphrase.filter(|passphrase| !passphrase.is_empty())
}

/// Compare without stopping at the first difference.
fn same_digest(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let difference = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(difference) == 0
}

/// The token of `Bearer <token>`. The scheme's case doesn't matter. An
/// empty token is no token.
fn bearer_token(value: &[u8]) -> Option<&[u8]> {
    let (scheme, token) = value.split_at_checked(7)?;
    (scheme.eq_ignore_ascii_case(b"Bearer ") && !token.is_empty()).then_some(token)
}

/// Wrong passphrases, and the wait they've earned.
#[derive(Debug, Default)]
pub struct Attempts {
    /// The wait which the last wrong passphrase started. Zero after a right
    /// one.
    wait: Duration,
    /// When the wait is over.
    until: Option<Instant>,
}

impl Attempts {
    /// How much of the wait is left, if it isn't over.
    pub fn waiting(&self, now: Instant) -> Option<Duration> {
        self.until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Count a wrong passphrase. Returns the wait it starts.
    pub fn wrong(&mut self, now: Instant) -> Duration {
        self.wait = if self.wait.is_zero() {
            FIRST_WAIT
        } else {
            (self.wait * 2).min(MAX_WAIT)
        };
        self.until = Some(now + self.wait);
        self.wait
    }

    /// A right passphrase: the waits start again from the first.
    pub fn right(&mut self) {
        *self = Attempts::default();
    }
}

/// Whether a request in mode `open` comes from this computer: its `Host`
/// names a loopback address, and so does its `Origin` if it has one.
/// Browsers send both. A web site on the internet can make a browser post
/// to `localhost`, but then the `Origin` is the web site's. And a name which
/// the site points at 127.0.0.1 (DNS rebinding) is in the `Host`. A request
/// without the headers isn't from a browser, and is let through.
fn from_loopback_page(headers: &HeaderMap) -> bool {
    let host_ok = headers.get(header::HOST).is_none_or(|host| {
        host.to_str()
            .ok()
            .and_then(strip_port)
            .is_some_and(is_loopback_name)
    });
    let origin_ok = headers.get(header::ORIGIN).is_none_or(|origin| {
        origin
            .to_str()
            .ok()
            .and_then(|origin| {
                origin
                    .strip_prefix("http://")
                    .or_else(|| origin.strip_prefix("https://"))
            })
            .and_then(strip_port)
            .is_some_and(is_loopback_name)
    });
    host_ok && origin_ok
}

/// Whether a request in chosen mode `open` comes from a page of this site,
/// or from no page at all. A browser sends `Origin` with every POST and PUT,
/// and the browser's same-origin rule is about the host and port the page
/// was loaded from, which is what the request's `Host` is. So the `Origin`'s
/// host and port must be the `Host`'s. Without an `Origin`, the request isn't
/// from a browser (eg: curl), and is taken.
///
/// A proxy can pass on another `Host` than the browser sent (nginx does,
/// unless told `proxy_set_header Host $http_host`). It then says what the browser
/// sent in `X-Forwarded-Host`, which is taken as well. That's safe: a web
/// site can't make a browser send `X-Forwarded-Host` to another site
/// without CORS letting it, and this server never does.
fn from_same_site(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some((scheme, origin)) = origin.to_str().ok().and_then(|o| o.split_once("://")) else {
        // Includes "null", from a sandboxed page or a file.
        return false;
    };
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "http" => 80,
        "https" => 443,
        _ => return false,
    };
    let Some(origin) = host_and_port(origin, default_port) else {
        return false;
    };

    let forwarded = headers
        .get("x-forwarded-host")
        .and_then(|value| value.to_str().ok())
        // A chain of proxies adds to the list. The first is the browser's.
        .and_then(|value| value.split(',').next())
        .map(str::trim);
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    [host, forwarded]
        .into_iter()
        .flatten()
        .filter_map(|authority| host_and_port(authority, default_port))
        .any(|authority| authority == origin)
}

/// The host, in lowercase, and the port of `host[:port]` or `[v6][:port]`,
/// with `default_port` if none is given.
fn host_and_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let host = strip_port(authority)?;
    // An IPv6 address must be in brackets, and a port is digits.
    if host.is_empty() || (host.contains(':') && !authority.starts_with('[')) {
        return None;
    }
    let after = if authority.starts_with('[') {
        &authority[authority.find(']')? + 1..]
    } else {
        &authority[host.len()..]
    };
    let port = match after.strip_prefix(':') {
        Some(port) => port.parse().ok()?,
        None if after.is_empty() => default_port,
        None => return None,
    };
    Some((host.to_ascii_lowercase(), port))
}

/// The host of `host[:port]` or `[v6][:port]`.
fn strip_port(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        return (after.is_empty() || after.starts_with(':')).then_some(host);
    }
    Some(match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    })
}

fn is_loopback_name(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn bearer(token: &str) -> HeaderMap {
        headers(&[(header::AUTHORIZATION, &format!("Bearer {token}"))])
    }

    #[test]
    fn test_modes() {
        let loopback = [
            "127.0.0.1:8080",
            "127.1.2.3:0",
            "[::1]:8080",
            "[::ffff:127.0.0.1]:80",
        ];
        let elsewhere = [
            "0.0.0.0:8080",
            "[::]:8080",
            "192.168.1.2:8080",
            "[fe80::1]:80",
        ];
        for listen in loopback {
            assert_eq!(
                WriteAccess::new(None, addr(listen)).name(),
                "open",
                "{listen}"
            );
            assert_eq!(WriteAccess::new(Some(""), addr(listen)).name(), "open");
        }
        for listen in elsewhere {
            assert_eq!(
                WriteAccess::new(None, addr(listen)).name(),
                "off",
                "{listen}"
            );
            assert_eq!(WriteAccess::new(Some(""), addr(listen)).name(), "off");
        }
        for listen in loopback.iter().chain(&elsewhere) {
            let access = WriteAccess::new(Some("x"), addr(listen));
            assert_eq!(access.name(), "passphrase", "{listen}");
        }
    }

    #[test]
    fn test_off_refuses_everything() {
        let access = WriteAccess::new(None, addr("0.0.0.0:8080"));
        assert_eq!(access.check(&HeaderMap::new()), Err(Refused::Off));
        assert_eq!(access.check(&bearer("anything")), Err(Refused::Off));
    }

    #[test]
    fn test_open_takes_only_loopback_pages() {
        let access = WriteAccess::new(None, addr("127.0.0.1:8080"));
        let ok = [
            vec![],
            vec![(header::HOST, "localhost:8080")],
            vec![(header::HOST, "127.0.0.1")],
            vec![(header::HOST, "[::1]:8080")],
            vec![
                (header::HOST, "LOCALHOST:8080"),
                (header::ORIGIN, "http://localhost:8080"),
            ],
            vec![(header::ORIGIN, "https://127.0.0.1")],
        ];
        for pairs in ok {
            assert_eq!(access.check(&headers(&pairs)), Ok(()), "{pairs:?}");
        }
        let refused = [
            vec![(header::HOST, "example.com")],
            vec![(header::HOST, "localhost.example.com:8080")],
            vec![(header::HOST, "127.0.0.1.nip.io")],
            vec![
                (header::HOST, "localhost:8080"),
                (header::ORIGIN, "https://example.com"),
            ],
            vec![(header::HOST, "localhost:8080"), (header::ORIGIN, "null")],
            vec![(header::ORIGIN, "file://")],
        ];
        for pairs in refused {
            assert_eq!(
                access.check(&headers(&pairs)),
                Err(Refused::OtherSite),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn test_passphrase() {
        let access = WriteAccess::new(Some("correct horse"), addr("0.0.0.0:80"));
        let t0 = Instant::now();
        let at = |h: &HeaderMap, secs: f64| access.check_at(h, t0 + Duration::from_secs_f64(secs));

        assert_eq!(at(&HeaderMap::new(), 0.0), Err(Refused::NoPassphrase));
        for value in ["Bearer ", "Basic Y29ycmVjdA==", "correct horse", "Bearer"] {
            let h = headers(&[(header::AUTHORIZATION, value)]);
            assert_eq!(at(&h, 0.0), Err(Refused::Malformed), "{value:?}");
        }
        // None of those were counted.
        assert_eq!(at(&bearer("correct horse"), 0.0), Ok(()));
        let lower = headers(&[(header::AUTHORIZATION, "bearer correct horse")]);
        assert_eq!(at(&lower, 0.0), Ok(()));

        for guess in ["correct hors", "correct horse ", "Correct horse"] {
            access_reset(&access);
            assert_eq!(
                at(&bearer(guess), 0.0),
                Err(Refused::Wrong(FIRST_WAIT)),
                "{guess:?}"
            );
        }
    }

    fn access_reset(access: &WriteAccess) {
        if let WriteAccess::Passphrase(p) = access {
            p.attempts.lock().unwrap().right();
        }
    }

    #[test]
    fn test_wrong_passphrases_wait() {
        let access = WriteAccess::new(Some("right"), addr("0.0.0.0:80"));
        let t0 = Instant::now();
        let at = |guess: &str, secs: f64| {
            access.check_at(&bearer(guess), t0 + Duration::from_secs_f64(secs))
        };
        let s = Duration::from_secs;

        assert_eq!(at("wrong", 0.0), Err(Refused::Wrong(s(1))));
        // During the wait, the right one is refused unchecked, and nothing
        // is added to the wait.
        assert_eq!(at("right", 0.5), Err(Refused::Waiting(s_f(0.5))));
        assert_eq!(at("wrong", 0.75), Err(Refused::Waiting(s_f(0.25))));
        // Each wrong one after a wait doubles it.
        assert_eq!(at("wrong", 1.0), Err(Refused::Wrong(s(2))));
        assert_eq!(at("wrong", 2.5), Err(Refused::Waiting(s_f(0.5))));
        assert_eq!(at("wrong", 3.0), Err(Refused::Wrong(s(4))));
        assert_eq!(at("wrong", 7.0), Err(Refused::Wrong(s(8))));
        // A right one after the wait starts it all again.
        assert_eq!(at("right", 15.0), Ok(()));
        assert_eq!(at("right", 15.0), Ok(()));
        assert_eq!(at("wrong", 15.0), Err(Refused::Wrong(s(1))));

        // Up to five minutes.
        let mut attempts = Attempts::default();
        let mut now = t0;
        let waits: Vec<u64> = (0..12)
            .map(|_| {
                let wait = attempts.wrong(now);
                assert_eq!(attempts.waiting(now), Some(wait));
                now += wait;
                assert_eq!(attempts.waiting(now), None);
                wait.as_secs()
            })
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
        attempts.right();
        assert_eq!(attempts.wrong(now), s(1));
    }

    fn s_f(secs: f64) -> Duration {
        Duration::from_secs_f64(secs)
    }

    #[test]
    fn test_choices() {
        use WriteAccessChoice::*;
        let lo = addr("127.0.0.1:8080");
        let all = addr("0.0.0.0:8080");
        let name = |choice, passphrase, listen| {
            WriteAccess::choose(choice, passphrase, listen).map(|access| access.name())
        };

        // `auto` is as before.
        for (passphrase, listen, expected) in [
            (None, lo, "open"),
            (Some(""), lo, "open"),
            (None, all, "off"),
            (Some("x"), lo, "passphrase"),
            (Some("x"), all, "passphrase"),
        ] {
            assert_eq!(name(Auto, passphrase, listen).unwrap(), expected);
        }

        for listen in [lo, all] {
            assert_eq!(name(Passphrase, Some("x"), listen).unwrap(), "passphrase");
            assert_eq!(name(Open, None, listen).unwrap(), "open");
            assert_eq!(name(Open, Some(""), listen).unwrap(), "open");
            assert_eq!(name(Off, None, listen).unwrap(), "off");
            assert_eq!(name(Off, Some("x"), listen).unwrap(), "off");

            for passphrase in [None, Some("")] {
                let err = name(Passphrase, passphrase, listen)
                    .unwrap_err()
                    .to_string();
                assert!(err.contains("INDUCTION_PASSPHRASE is not set"), "{err}");
            }
            let err = name(Open, Some("x"), listen).unwrap_err().to_string();
            assert!(err.contains("INDUCTION_PASSPHRASE is set too"), "{err}");
        }

        // Chosen `off` refuses even the passphrase.
        let off = WriteAccess::choose(Off, Some("x"), lo).unwrap();
        assert_eq!(off.check(&bearer("x")), Err(Refused::OffChosen));
        assert_eq!(off.check(&HeaderMap::new()), Err(Refused::OffChosen));
        // Chosen `passphrase` works as worked out `passphrase` does.
        let pass = WriteAccess::choose(Passphrase, Some("x"), lo).unwrap();
        assert_eq!(pass.check(&bearer("x")), Ok(()));
        assert_eq!(pass.check(&HeaderMap::new()), Err(Refused::NoPassphrase));
    }

    #[test]
    fn test_chosen_open_takes_its_own_site() {
        let access =
            WriteAccess::choose(WriteAccessChoice::Open, None, addr("0.0.0.0:80")).unwrap();
        let ok = [
            // Not from a browser.
            vec![],
            vec![(header::HOST, "heat.example.com")],
            vec![
                (header::HOST, "heat.example.com"),
                (header::AUTHORIZATION, "Bearer x"),
            ],
            // The same host and port.
            vec![
                (header::HOST, "heat.example.com"),
                (header::ORIGIN, "https://heat.example.com"),
            ],
            vec![
                (header::HOST, "Heat.Example.com:443"),
                (header::ORIGIN, "https://heat.example.com"),
            ],
            vec![
                (header::HOST, "heat.example.com:8080"),
                (header::ORIGIN, "http://heat.example.com:8080"),
            ],
            vec![
                (header::HOST, "[::1]:8080"),
                (header::ORIGIN, "http://[::1]:8080"),
            ],
            vec![
                (header::HOST, "192.168.1.5"),
                (header::ORIGIN, "http://192.168.1.5"),
            ],
            // Through a proxy which passes on another `Host`.
            vec![
                (header::HOST, "127.0.0.1:8080"),
                (header::ORIGIN, "https://heat.example.com"),
                (
                    header::HeaderName::from_static("x-forwarded-host"),
                    "heat.example.com, inner.proxy",
                ),
            ],
        ];
        for pairs in ok {
            assert_eq!(access.check(&headers(&pairs)), Ok(()), "{pairs:?}");
        }

        let refused = [
            // Another site.
            vec![
                (header::HOST, "heat.example.com"),
                (header::ORIGIN, "https://evil.example"),
            ],
            vec![
                (header::HOST, "heat.example.com"),
                (header::ORIGIN, "https://heat.example.com.evil.example"),
            ],
            // The same host on another port is another site.
            vec![
                (header::HOST, "heat.example.com:8080"),
                (header::ORIGIN, "http://heat.example.com:8081"),
            ],
            vec![
                (header::HOST, "heat.example.com"),
                (header::ORIGIN, "https://heat.example.com:8443"),
            ],
            // http's port isn't https's.
            vec![
                (header::HOST, "heat.example.com:443"),
                (header::ORIGIN, "http://heat.example.com"),
            ],
            vec![(header::HOST, "heat.example.com"), (header::ORIGIN, "null")],
            vec![(header::ORIGIN, "https://heat.example.com")],
            vec![
                (header::HOST, "heat.example.com"),
                (header::ORIGIN, "file://heat.example.com"),
            ],
        ];
        for pairs in refused {
            assert_eq!(
                access.check(&headers(&pairs)),
                Err(Refused::CrossSite),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn test_host_and_port() {
        assert_eq!(host_and_port("a.b", 80), Some(("a.b".into(), 80)));
        assert_eq!(host_and_port("A.b:81", 80), Some(("a.b".into(), 81)));
        assert_eq!(host_and_port("[::1]", 443), Some(("::1".into(), 443)));
        assert_eq!(host_and_port("[::1]:8", 443), Some(("::1".into(), 8)));
        assert_eq!(host_and_port("a.b:x", 80), None);
        assert_eq!(host_and_port("::1", 80), None);
        assert_eq!(host_and_port(":80", 80), None);
        assert_eq!(host_and_port("a.b:99999", 80), None);
    }

    #[test]
    fn test_same_digest() {
        let a = [7u8; 32];
        let mut b = a;
        assert!(same_digest(&a, &b));
        b[31] ^= 1;
        assert!(!same_digest(&a, &b));
    }

    #[test]
    fn test_strip_port() {
        assert_eq!(strip_port("localhost:8080"), Some("localhost"));
        assert_eq!(strip_port("localhost"), Some("localhost"));
        assert_eq!(strip_port("[::1]:8080"), Some("::1"));
        assert_eq!(strip_port("[::1]"), Some("::1"));
        assert_eq!(strip_port("[::1]x"), None);
    }
}
