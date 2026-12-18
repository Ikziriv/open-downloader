//! Magnet URI parser and [`Fetcher`] resolver (`magnet:?xt=urn:btih:...`).
//!
//! Resolves Magnet links into structured [`Resource`] previews (info hash,
//! display name, exact length, and tracker list). Full BitTorrent peer-to-peer
//! transfer can be plugged into [`MagnetFetcher::download`] cleanly without
//! changing any public API contract.

use crate::fetcher::{
    BoxFuture, FetchContext, Fetcher, FileEntry, ResolveRequest, Resource, ResourceMeta,
};
use crate::{Category, DownloadOutcome, Error, StreamKind, sanitize_filename};

/// Parsed fields from a BitTorrent Magnet URI.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MagnetLink {
    pub info_hash: String,
    pub display_name: Option<String>,
    pub exact_length: Option<u64>,
    pub trackers: Vec<String>,
}

/// Parse a `magnet:?...` URI into a [`MagnetLink`].
pub fn parse_magnet(uri: &str) -> Result<MagnetLink, Error> {
    let rest = uri
        .trim()
        .strip_prefix("magnet:?")
        .ok_or_else(|| Error::InvalidState("not a magnet:? URI".into()))?;

    let mut info_hash: Option<String> = None;
    let mut display_name: Option<String> = None;
    let mut exact_length: Option<u64> = None;
    let mut trackers = Vec::new();

    for pair in rest.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "xt" => {
                if let Some(hash) = v
                    .strip_prefix("urn:btih:")
                    .or_else(|| v.strip_prefix("urn:btmh:"))
                    && !hash.is_empty()
                {
                    info_hash = Some(hash.to_ascii_lowercase());
                }
            }
            "dn" => {
                let decoded = percent_decode_plus(v);
                if let Some(clean) = sanitize_filename(&decoded) {
                    display_name = Some(clean);
                }
            }
            "xl" => {
                exact_length = v.parse::<u64>().ok();
            }
            "tr" => {
                let tr = percent_decode_plus(v);
                if !tr.is_empty() {
                    trackers.push(tr);
                }
            }
            _ => {}
        }
    }

    let info_hash =
        info_hash.ok_or_else(|| Error::InvalidState("magnet URI missing xt=urn:btih: hash".into()))?;

    Ok(MagnetLink {
        info_hash,
        display_name,
        exact_length,
        trackers,
    })
}

/// Built-in `magnet:` protocol fetcher providing full `Resolve` inspection.
#[derive(Default)]
pub struct MagnetFetcher;

impl Fetcher for MagnetFetcher {
    fn name(&self) -> &'static str {
        "magnet"
    }

    fn schemes(&self) -> &'static [&'static str] {
        &["magnet"]
    }

    fn resolve<'a>(&'a self, req: &'a ResolveRequest) -> BoxFuture<'a, Result<Resource, Error>> {
        Box::pin(async move {
            let m = parse_magnet(&req.url)?;
            let name = m
                .display_name
                .clone()
                .unwrap_or_else(|| format!("torrent-{}", &m.info_hash[..m.info_hash.len().min(12)]));
            let category = Category::detect(&name, StreamKind::File, None);
            Ok(Resource {
                name: name.clone(),
                total_size: m.exact_length,
                range_supported: false,
                files: vec![FileEntry {
                    index: 0,
                    name,
                    path: String::new(),
                    size: m.exact_length,
                    selected: true,
                }],
                meta: ResourceMeta {
                    protocol: "magnet".into(),
                    kind: StreamKind::File,
                    category,
                    etag: None,
                    content_type: Some("application/x-bittorrent".into()),
                    resolved_url: req.url.clone(),
                    extra: serde_json::to_value(&m)?,
                },
            })
        })
    }

    fn download<'a>(&'a self, _ctx: FetchContext) -> BoxFuture<'a, Result<DownloadOutcome, Error>> {
        Box::pin(async move {
            Err(Error::UnsupportedProtocol(
                "magnet peer-to-peer transfer requires the upcoming od-proto-bt backend (resolve preview is supported)".into(),
            ))
        })
    }
}

fn percent_decode_plus(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_magnet_uri_with_trackers_and_name() {
        let uri = "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&dn=Ubuntu+24.04.iso&xl=5368709120&tr=udp%3A%2F%2Ftracker.example.com%3A6969";
        let m = parse_magnet(uri).unwrap();
        assert_eq!(m.info_hash, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(m.display_name.as_deref(), Some("Ubuntu 24.04.iso"));
        assert_eq!(m.exact_length, Some(5_368_709_120));
        assert_eq!(m.trackers, vec!["udp://tracker.example.com:6969"]);
    }
}
