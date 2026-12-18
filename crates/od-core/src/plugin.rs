//! Declarative Gopeed-style Extension / Plugin Manifest Manager (`extensions/*.json`).
//!
//! Lets users add custom URL rewriters and header injectors without recompiling
//! Rust or embedding a heavyweight JS engine. Plugs directly into
//! [`crate::FetcherRegistry`] via [`PluginInterceptor`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::fetcher::{BoxFuture, ResolveRequest, ResourceInterceptor};
use crate::{Error, auth_token_path};

/// URL string rewrite rule inside a [`PluginManifest`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RewriteRule {
    pub find: String,
    pub replace: String,
}

/// Declarative extension manifest persisted as `<extensions_dir>/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Hostname or wildcard URL prefixes (`https://cdn.example.com/*` or `example.com`).
    #[serde(default)]
    pub matches: Vec<String>,
    /// Optional URL rewrite applied when a pattern matches.
    #[serde(default)]
    pub rewrite: Option<RewriteRule>,
    /// Extra HTTP headers injected on matched requests.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

fn default_enabled() -> bool {
    true
}

impl PluginManifest {
    pub fn matches_url(&self, url: &str) -> bool {
        if !self.enabled || self.matches.is_empty() {
            return false;
        }
        let lower = url.to_ascii_lowercase();
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
        self.matches.iter().any(|pat| {
            let p = pat.trim().to_ascii_lowercase();
            if p.is_empty() {
                return false;
            }
            if let Some(prefix) = p.strip_suffix('*') {
                lower.starts_with(prefix)
            } else if p.starts_with("http://") || p.starts_with("https://") {
                lower == p
            } else {
                host.as_deref()
                    .is_some_and(|h| h == p || h.ends_with(&format!(".{p}")))
            }
        })
    }

    pub fn apply(&self, req: &ResolveRequest) -> Option<ResolveRequest> {
        if !self.matches_url(&req.url) {
            return None;
        }
        let mut next = req.clone();
        if let Some(rw) = &self.rewrite
            && !rw.find.is_empty()
        {
            next.url = next.url.replace(&rw.find, &rw.replace);
        }
        for (k, v) in &self.headers {
            if !next
                .headers
                .iter()
                .any(|(ek, _)| ek.eq_ignore_ascii_case(k))
            {
                next.headers.push((k.clone(), v.clone()));
            }
        }
        Some(next)
    }
}

/// Manages installed [`PluginManifest`]s on disk and in memory.
#[derive(Clone)]
pub struct PluginManager {
    dir: PathBuf,
    plugins: Arc<RwLock<Vec<PluginManifest>>>,
}

impl PluginManager {
    pub fn default_dir() -> PathBuf {
        auth_token_path().with_file_name("extensions")
    }

    pub fn load(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let mut list = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Ok(bytes) = std::fs::read(&path)
                    && let Ok(manifest) = serde_json::from_slice::<PluginManifest>(&bytes)
                {
                    list.push(manifest);
                }
            }
        }
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Self {
            dir,
            plugins: Arc::new(RwLock::new(list)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn list(&self) -> Vec<PluginManifest> {
        self.plugins
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn install(&self, manifest: PluginManifest) -> Result<PluginManifest, Error> {
        let safe_id = crate::sanitize_filename(&manifest.id)
            .ok_or_else(|| Error::InvalidState("invalid plugin id".into()))?;
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{safe_id}.json"));
        std::fs::write(&path, serde_json::to_vec_pretty(&manifest)?)?;
        if let Ok(mut guard) = self.plugins.write() {
            guard.retain(|p| p.id != manifest.id);
            guard.push(manifest.clone());
            guard.sort_by(|a, b| a.id.cmp(&b.id));
        }
        Ok(manifest)
    }

    pub fn remove(&self, id: &str) -> Result<bool, Error> {
        let safe_id = crate::sanitize_filename(id)
            .ok_or_else(|| Error::InvalidState("invalid plugin id".into()))?;
        let path = self.dir.join(format!("{safe_id}.json"));
        let existed = path.exists();
        if existed {
            std::fs::remove_file(&path)?;
        }
        if let Ok(mut guard) = self.plugins.write() {
            guard.retain(|p| p.id != id);
        }
        Ok(existed)
    }

    /// Create a [`ResourceInterceptor`] backed by this manager's live plugin list.
    pub fn as_interceptor(&self) -> Arc<dyn ResourceInterceptor> {
        Arc::new(PluginInterceptor {
            manager: self.clone(),
        })
    }
}

struct PluginInterceptor {
    manager: PluginManager,
}

impl ResourceInterceptor for PluginInterceptor {
    fn name(&self) -> &str {
        "user-plugins"
    }

    fn rewrite<'a>(
        &'a self,
        req: &'a ResolveRequest,
    ) -> BoxFuture<'a, Result<Option<ResolveRequest>, Error>> {
        Box::pin(async move {
            let plugins = self.manager.list();
            let mut cur = req.clone();
            let mut changed = false;
            for p in plugins {
                if let Some(updated) = p.apply(&cur) {
                    cur = updated;
                    changed = true;
                }
            }
            Ok(changed.then_some(cur))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_install_match_rewrite_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = PluginManager::load(dir.path());

        let manifest = PluginManifest {
            id: "cdn-direct".into(),
            name: "CDN Direct".into(),
            version: "1.0.0".into(),
            description: "Rewrites view links to direct downloads".into(),
            enabled: true,
            matches: vec!["https://files.example.com/view/*".into()],
            rewrite: Some(RewriteRule {
                find: "/view/".into(),
                replace: "/raw/".into(),
            }),
            headers: vec![("x-plugin".into(), "cdn-direct".into())],
        };

        mgr.install(manifest).unwrap();
        assert_eq!(mgr.list().len(), 1);

        let req = ResolveRequest::new("https://files.example.com/view/release.zip");
        let rewritten = mgr.list()[0].apply(&req).expect("should match");
        assert_eq!(rewritten.url, "https://files.example.com/raw/release.zip");
        assert_eq!(rewritten.headers.len(), 1);

        assert!(mgr.remove("cdn-direct").unwrap());
        assert!(mgr.list().is_empty());
    }
}
