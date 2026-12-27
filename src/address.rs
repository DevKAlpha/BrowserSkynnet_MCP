//! What the browser opens: web pages, and nothing else.
//!
//! An agent could ask for a file of this machine (`file:`), a script
//! (`javascript:`) or a program of the system (`ms-settings:`, `vscode:`).
//! Only `http`, `https` and the empty page go through.

use url::Url;

/// The empty page a new tab starts from.
pub const BLANK: &str = "about:blank";

/// Whether `url` is an address the browser may show.
pub fn is_web(url: &Url) -> bool {
    match url.scheme() {
        "http" | "https" => url.host_str().is_some_and(|host| !host.is_empty()),
        "about" => url.as_str() == BLANK,
        _ => false,
    }
}

/// The web address `text` stands for, or `None` when it is not one.
///
/// `example.com/a` and `localhost:3000` are web addresses without their
/// scheme: `https` is added, or `http` for this machine. Any other scheme is
/// refused.
pub fn web_address(text: &str) -> Option<Url> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if text == BLANK || has_scheme(text) {
        text.to_owned()
    } else if looks_like_host(text) {
        let scheme = if is_this_machine(text) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{text}")
    } else {
        return None;
    };
    Url::parse(&with_scheme).ok().filter(is_web)
}

/// `scheme:` at the start, as in `https://` or `mailto:`. A port after a
/// host (`localhost:3000`) is not a scheme.
fn has_scheme(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let valid = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    let port = rest
        .split(['/', '?', '#'])
        .next()
        .is_some_and(|port| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
    valid && !(port && looks_like_host(scheme))
}

/// A host name with a dot (`example.com`), an address (`10.0.0.1`), or
/// this machine.
fn looks_like_host(text: &str) -> bool {
    let host = text.split(['/', '?', '#', ':']).next().unwrap_or_default();
    !host.is_empty() && (host.contains('.') || host.eq_ignore_ascii_case("localhost"))
}

fn is_this_machine(text: &str) -> bool {
    let host = text.split(['/', '?', '#', ':']).next().unwrap_or_default();
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(text: &str) -> Option<String> {
        web_address(text).map(|url| url.to_string())
    }

    #[test]
    fn web_pages_open() {
        for (text, address) in [
            ("https://example.com/a?b=1", "https://example.com/a?b=1"),
            ("http://example.com", "http://example.com/"),
            (" example.com/docs ", "https://example.com/docs"),
            ("localhost:5173", "http://localhost:5173/"),
            ("127.0.0.1:8080/x", "http://127.0.0.1:8080/x"),
            ("about:blank", "about:blank"),
        ] {
            assert_eq!(opened(text).as_deref(), Some(address));
        }
    }

    #[test]
    fn nothing_else_opens() {
        for text in [
            "",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,<b>x</b>",
            "ms-settings:privacy",
            "vscode://file/c:/x",
            "view-source:https://example.com",
            "about:config",
            "chrome://settings",
            "edge://settings",
            "devtools://devtools",
            "notes",
            "two words",
            "https://",
        ] {
            assert_eq!(opened(text), None, "{text}");
        }
    }
}
