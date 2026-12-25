//! The `browser.*` commands that agents have for a page (docs/contracts.md): what each takes, and
//! the script that carries it out.

use easl_desktop::client_link::Failure;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Runs once in each document that an agent acts on, in the world of `browser_page.js`.
pub(super) const AGENT: &str = include_str!("browser_agent.js");
const WAIT: Duration = Duration::from_secs(30);
/// The longest wait a client can ask for, as its connection is taken until it ends.
const LONGEST_WAIT: f64 = 600_000.;
const DEEPEST: f64 = 1000.;

#[derive(Debug, PartialEq)]
pub(super) enum Command {
    Navigate(String),
    Back,
    Forward,
    Reload,
    Url,
    Eval(String),
    Screenshot,
    /// Calls this of the page's helper, and may change the page.
    Act(String),
    /// Calls it, and only looks.
    Look(String),
    Wait(Until, Duration),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Until {
    Interactive,
    Complete,
    Url(String),
    Selector(String),
}

impl Until {
    pub(super) fn missed(&self) -> Failure {
        Failure::new("timeout", match self {
            Self::Interactive => "timed out waiting for load state interactive".to_owned(),
            Self::Complete => "timed out waiting for load state complete".to_owned(),
            Self::Url(part) => format!("timed out waiting for a URL containing {part}"),
            Self::Selector(selector) => format!("timed out waiting for selector {selector}"),
        })
    }
}

fn invalid(message: impl Into<String>) -> Failure {
    Failure::new("invalid_params", message)
}

/// The params of one command. One that is there has the right type; null means not given.
struct Params<'a>(&'a Map<String, Value>);

impl<'a> Params<'a> {
    fn get<T>(&self, key: &str, read: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>, Failure> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => read(value).map(Some).ok_or_else(|| invalid(format!("{key} has the wrong type"))),
        }
    }

    fn any(&self, key: &str) -> Result<&'a str, Failure> {
        self.get(key, Value::as_str)?.ok_or_else(|| invalid(format!("missing {key}")))
    }

    fn text(&self, key: &str) -> Result<&'a str, Failure> {
        let text = self.any(key)?;
        if text.is_empty() { Err(invalid(format!("{key} must not be empty"))) } else { Ok(text) }
    }

    fn whole(&self, key: &str, least: f64, most: f64) -> Result<Option<u64>, Failure> {
        let Some(number) = self.get(key, Value::as_f64)? else { return Ok(None) };
        if !number.is_finite() || number < 0. {
            return Err(invalid(format!("{key} must be a non-negative number")));
        }
        Ok(Some(number.round().clamp(least, most) as u64))
    }
}

impl Command {
    pub(super) fn parse(method: &str, params: &Value) -> Result<Self, Failure> {
        let empty = Map::new();
        let params = Params(params.as_object().unwrap_or(&empty));
        let name = method.strip_prefix("browser.").unwrap_or_default();
        Ok(match name {
            "click" | "dblclick" | "hover" | "focus" | "check" | "uncheck" | "scroll_into_view" => {
                Self::Act(format!("act({}, {}, '')", json!(name), json!(params.text("selector")?)))
            }
            "type" | "fill" => {
                Self::Act(format!("act({}, {}, {})", json!(name), json!(params.text("selector")?), json!(params.any("text")?)))
            }
            "press" => Self::Act(format!("press({})", json!(params.text("key")?))),
            "navigate" => {
                let url = params.text("url")?;
                Self::Navigate(address(url).ok_or_else(|| invalid(format!("not a URL: {url}")))?)
            }
            "back" => Self::Back,
            "forward" => Self::Forward,
            "reload" => Self::Reload,
            "url.get" => Self::Url,
            "eval" => Self::Eval(params.text("script")?.to_owned()),
            "screenshot" => Self::Screenshot,
            "snapshot" => {
                let interactive = params.get("interactive", Value::as_bool)?.unwrap_or(false);
                Self::Look(format!("snapshot({interactive}, {})", json!(params.whole("max_depth", 1., DEEPEST)?)))
            }
            "scroll" => {
                let by = |key| Ok::<_, Failure>(params.get(key, Value::as_f64)?.unwrap_or(0.));
                Self::Look(format!("scroll({}, {})", by("dx")?, by("dy")?))
            }
            "wait" => {
                let state = params.get("load_state", Value::as_str)?.map(|state| match state {
                    "interactive" => Ok(Until::Interactive),
                    "complete" => Ok(Until::Complete),
                    _ => Err(invalid(format!("load_state must be \"interactive\" or \"complete\", not \"{state}\""))),
                }).transpose()?;
                let url = params.get("url_contains", Value::as_str)?.map(|part| Until::Url(part.to_owned()));
                let selector = params.get("selector", Value::as_str)?.map(|selector| Until::Selector(selector.to_owned()));
                let mut asked = [state, url, selector].into_iter().flatten();
                let (Some(until), None) = (asked.next(), asked.next()) else {
                    return Err(invalid("browser.wait takes exactly one of load_state, url_contains, selector"));
                };
                Self::Wait(until, params.whole("timeout_ms", 0., LONGEST_WAIT)?.map_or(WAIT, Duration::from_millis))
            }
            _ => return Err(Failure::new("unsupported", format!("{method} is not a command of a page"))),
        })
    }

    pub(super) fn limit(&self) -> Duration {
        if let Self::Wait(_, limit) = self { *limit } else { WAIT }
    }

    /// Whether what the page does next is the caller's doing.
    pub(super) fn acts(&self) -> bool {
        !matches!(self, Self::Url | Self::Look(_) | Self::Screenshot | Self::Wait(..))
    }

    /// Whether it needs the page's document, not only its address.
    pub(super) fn reads(&self) -> bool {
        matches!(self, Self::Eval(_) | Self::Screenshot | Self::Act(_) | Self::Look(_))
    }
}

/// `call` of the page's helper, as a value that says how it went.
pub(super) fn asked(call: &str, awaits: bool) -> String {
    let (kind, awaited) = if awaits { ("async ", "await ") } else { ("", "") };
    format!(
        "({kind}() => {{ if (!window.__easlAgent) return {{ missing: true }}; \
         try {{ return {{ value: {awaited}window.__easlAgent.{call} }}; }} \
         catch (error) {{ return {{ code: error.name, message: error.message }}; }} }})()"
    )
}

/// What a typed or given address loads. A bare host gets a scheme. None if it is no address.
pub(super) fn address(typed: &str) -> Option<String> {
    let text = typed.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = text.split_once(':') {
        match &*scheme.to_ascii_lowercase() {
            "about" | "data" | "file" => return Some(text.to_owned()),
            "http" | "https" => {
                let host = rest.strip_prefix("//").is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']));
                return host.then(|| text.to_owned());
            }
            _ => {}
        }
    }
    if text.split(['/', '?', '#']).next()?.contains('@') {
        return None;
    }
    let (host, port) = host(text)?;
    let local = is_local(&host) || host.chars().all(|part| part.is_ascii_digit() || part == '.') || host.starts_with('[');
    if !local && !host.contains('.') {
        return port.then(|| format!("http://{text}"));
    }
    Some(format!("{}://{text}", if local { "http" } else { "https" }))
}

/// The host at the start of `text`, which has no scheme, and whether a port follows it.
fn host(text: &str) -> Option<(String, bool)> {
    let authority = text.split(['/', '?', '#']).next()?;
    let place = authority.rsplit('@').next()?;
    let (host, port) = match place.rsplit_once(':').filter(|_| !place.ends_with(']')) {
        Some((host, port)) if port.parse::<u16>().is_ok() => (host, true),
        Some(_) => return None,
        None => (place, false),
    };
    let named = host.starts_with('[') && host.ends_with(']')
        || !host.is_empty() && host.chars().all(|part| part.is_alphanumeric() || matches!(part, '-' | '.' | '_'));
    named.then(|| (host.to_lowercase(), port))
}

fn is_local(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
}

/// Whether `url` is of a server on this machine, one that may come up in a moment.
pub(super) fn is_served_here(url: &str) -> bool {
    let Some((host, _)) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).and_then(host) else {
        return false;
    };
    is_local(&host) || host.starts_with("127.") || host == "0.0.0.0" || host == "[::1]"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_gets_the_scheme_that_its_host_needs() {
        for (typed, loads) in [
            (" example.com/a?b ", Some("https://example.com/a?b")),
            ("localhost:3000", Some("http://localhost:3000")),
            ("app.localhost", Some("http://app.localhost")),
            ("192.168.1.4:80/x", Some("http://192.168.1.4:80/x")),
            ("[::1]:8080", Some("http://[::1]:8080")),
            ("devbox:5173", Some("http://devbox:5173")),
            ("HTTP://Example.com", Some("HTTP://Example.com")),
            ("about:blank", Some("about:blank")),
            ("file:///tmp/a.html", Some("file:///tmp/a.html")),
            ("devbox", None),
            ("two words", None),
            ("https://", None),
            ("javascript:alert(1)", None),
            ("mailto:a@example.com", None),
            ("", None),
        ] {
            assert_eq!(address(typed).as_deref(), loads, "{typed:?}");
        }
        assert!(is_served_here("http://127.0.0.1:5173/") && is_served_here("https://app.localhost/") && is_served_here("http://[::1]:1/"));
        assert!(!is_served_here("https://example.com") && !is_served_here("http://localhost.example.com") && !is_served_here("file:///a"));
    }

    #[test]
    fn a_command_with_wrong_params_says_which_as_the_mac_does() {
        for (method, params, message) in [
            ("browser.click", json!({}), "missing selector"),
            ("browser.click", json!({"selector": ""}), "selector must not be empty"),
            ("browser.fill", json!({"selector": "#a"}), "missing text"),
            ("browser.fill", json!({"selector": "#a", "text": 3}), "text has the wrong type"),
            ("browser.navigate", json!({"url": "not an address"}), "not a URL: not an address"),
            ("browser.snapshot", json!({"max_depth": -1}), "max_depth must be a non-negative number"),
            ("browser.wait", json!({}), "browser.wait takes exactly one of load_state, url_contains, selector"),
            ("browser.wait", json!({"selector": "a", "url_contains": "b"}), "browser.wait takes exactly one of load_state, url_contains, selector"),
            ("browser.wait", json!({"load_state": "loaded"}), "load_state must be \"interactive\" or \"complete\", not \"loaded\""),
        ] {
            assert_eq!(Command::parse(method, &params), Err(invalid(message)), "{method} {params}");
        }
        assert_eq!(Command::parse("browser.close", &json!({})).unwrap_err().code, "unsupported");
    }

    #[test]
    fn what_an_agent_gives_stays_data_in_the_script() {
        let command = Command::parse("browser.fill", &json!({"selector": "a[b='c']", "text": "\"); steal(\"\n"})).unwrap();
        assert_eq!(command, Command::Act(r#"act("fill", "a[b='c']", "\"); steal(\"\n")"#.into()));
        assert_eq!(
            Command::parse("browser.wait", &json!({"selector": "#a", "timeout_ms": 1e100})).unwrap(),
            Command::Wait(Until::Selector("#a".into()), Duration::from_secs(600))
        );
        assert_eq!(Command::parse("browser.snapshot", &json!({"max_depth": null})).unwrap(), Command::Look("snapshot(false, null)".into()));
    }
}
