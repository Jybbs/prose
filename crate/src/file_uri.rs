//! Converts between native filesystem paths and file URIs.

use std::path::{Path, PathBuf};

use fluent_uri::pct_enc::{
    EStr, EString,
    encoder::{Path as PathEncoder, RegName},
};
use lsp_types::Uri;

const SCHEME: &str = "file";

/// Renders an absolute source path as a percent-encoded `file://` URI,
/// passing a relative path through unchanged.
pub(crate) fn from_path(name: &str) -> String {
    if !Path::new(name).is_absolute() {
        return name.to_owned();
    }
    if cfg!(windows) {
        return windows_uri(name);
    }
    encode("", name)
}

fn encode(host: &str, path: &str) -> String {
    let mut encoded = EString::<PathEncoder>::new();
    encoded.encode_str::<PathEncoder>(path);
    format!("{SCHEME}://{host}{encoded}")
}

fn windows_uri(name: &str) -> String {
    let path = name.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    if let Some(unc) = path
        .strip_prefix("//")
        .or_else(|| path.strip_prefix("UNC/"))
        && let Some((host, share)) = unc.split_once('/')
    {
        let mut server = EString::<RegName>::new();
        server.encode_str::<RegName>(host);
        return encode(server.as_str(), &format!("/{share}"));
    }
    encode("", &format!("/{path}"))
}

pub(crate) fn is_file(uri: &Uri) -> bool {
    uri.scheme()
        .is_some_and(|scheme| scheme.as_str().eq_ignore_ascii_case(SCHEME))
}

/// A local absolute path, or a network share on a platform with UNC paths.
pub(crate) fn to_path(uri: &Uri) -> Option<PathBuf> {
    decode(uri, cfg!(windows))
}

fn decode(uri: &Uri, windows: bool) -> Option<PathBuf> {
    if !is_file(uri) || uri.query().is_some() || uri.fragment().is_some() {
        return None;
    }
    // Only a registered name can be a UNC server. Userinfo, ports
    // and bracketed IP literals do not name filesystem authorities.
    let host = EStr::<RegName>::new(uri.authority().map_or("", |a| a.as_str()))?
        .decode()
        .to_string()
        .ok()?;
    let raw = uri.path().as_str();
    if raw
        .as_bytes()
        .windows(3)
        .any(|part| part.eq_ignore_ascii_case(b"%2f"))
    {
        return None;
    }
    let path = uri.path().as_estr().decode().into_string().ok()?;
    let rest = path.strip_prefix('/')?;
    if path.contains('\0') || windows && path.contains('\\') {
        return None;
    }
    let drive = matches!(rest.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic());
    let local = host.is_empty() || host.eq_ignore_ascii_case("localhost") && (!windows || drive);
    if !local {
        if !windows
            || !host
                .chars()
                .all(|c| c.is_alphanumeric() || ".-_".contains(c))
            || matches!(&*host, "." | "..")
            || rest.is_empty()
            || rest.starts_with('/')
            || rest.contains(':')
        {
            return None;
        }
        return Some(PathBuf::from(format!(
            r"\\{host}{}",
            path.replace('/', r"\")
        )));
    }
    if windows {
        if drive {
            return Some(PathBuf::from(rest.replace('/', r"\")));
        }
        if rest.starts_with('/') || rest.contains(':') {
            return None;
        }
    }
    Some(PathBuf::from(path.as_ref()))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn from_path_passes_a_relative_path_through_unchanged() {
        assert_eq!(from_path("src/My Project/mod.py"), "src/My Project/mod.py");
    }

    #[cfg(unix)]
    #[rstest]
    #[case("/tmp/My Project/mod.py", "file:///tmp/My%20Project/mod.py")]
    #[case("/tmp/café/mod.py", "file:///tmp/caf%C3%A9/mod.py")]
    #[case("/tmp/a#b?c[d]/mod.py", "file:///tmp/a%23b%3Fc%5Bd%5D/mod.py")]
    fn from_path_percent_encodes_an_absolute_path(#[case] path: &str, #[case] expected: &str) {
        assert_eq!(from_path(path), expected);
    }

    #[rstest]
    #[case(r"C:\Users\x #%.py", "file:///C:/Users/x%20%23%25.py")]
    #[case(r"\\server\share\café.py", "file://server/share/caf%C3%A9.py")]
    #[case(r"\\localhost\share\mod.py", "file://localhost/share/mod.py")]
    #[case(r"\\café\share\x y.py", "file://caf%C3%A9/share/x%20y.py")]
    fn windows_paths_round_trip(#[case] path: &str, #[case] expected: &str) {
        let encoded = windows_uri(path);
        assert_eq!(encoded, expected);
        assert_eq!(
            decode(&encoded.parse().expect("URI"), true),
            Some(PathBuf::from(path))
        );
    }

    #[rstest]
    #[case("file://user@server/share/mod.py")]
    #[case("file://localhost:80/share/mod.py")]
    #[case("file://%FF/share/mod.py")]
    #[case("file:///tmp/a%2fb")]
    #[case("file:///tmp/%00")]
    #[case("file:///tmp/%ff")]
    #[case("file:relative.py")]
    fn rejects_invalid_paths_and_authorities(#[case] document: &str) {
        let uri = document.parse().expect("URI");
        assert_eq!(decode(&uri, true), None);
        assert_eq!(decode(&uri, false), None);
    }
}
