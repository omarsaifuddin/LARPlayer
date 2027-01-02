//! The configured music sources, which one is active, and the providers built from them.
//!
//! A source whose secret cannot be read stays listed with its problem; it never blocks
//! the others. The active source falls back at runtime, but the stored choice is only
//! rewritten when the listener switches explicitly.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;

use crate::config::{SourceConfig, SourcesConfig};
use crate::local::LocalProvider;
use crate::provider::{Provider, SourceId, SourceKind};
use crate::spotify::SpotifyProvider;
use crate::subsonic::SubsonicProvider;
use crate::tidal::TidalProvider;

/// What the source switcher lists.
#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub id: SourceId,
    pub name: String,
    pub kind: SourceKind,
    pub active: bool,
    pub problem: Option<String>,
}

/// Every configured source, the providers that could be built, and the active one.
#[derive(Clone)]
pub struct Sources {
    config: SourcesConfig,
    providers: HashMap<SourceId, Arc<dyn Provider>>,
    problems: HashMap<SourceId, String>,
    active: Option<SourceId>,
}

impl Sources {
    /// The stored sources without reading a secret, so the window can open first.
    pub fn load_configs() -> Self {
        let config = SourcesConfig::load().unwrap_or_default();
        Self {
            config,
            providers: HashMap::new(),
            problems: HashMap::new(),
            active: None,
        }
    }

    pub fn has_configs(&self) -> bool {
        !self.config.sources.is_empty()
    }

    /// Some stored accounts couldn't be read.
    pub fn incomplete(&self) -> bool {
        self.config.incomplete
    }

    /// Reads the stored config and builds every provider it can. Never fails.
    pub fn load() -> Self {
        let config = SourcesConfig::load().unwrap_or_default();
        let mut providers = HashMap::new();
        let mut problems = HashMap::new();
        for source in &config.sources {
            let built = match source.kind {
                SourceKind::Spotify | SourceKind::Local => build_provider(source, ""),
                _ => source
                    .secret()
                    .and_then(|secret| build_provider(source, &secret)),
            };
            match built {
                Ok(provider) => {
                    debug_assert_eq!(provider.id(), &source.id);
                    debug_assert_eq!(provider.kind(), source.kind);
                    providers.insert(source.id.clone(), provider);
                }
                Err(error) => {
                    problems.insert(source.id.clone(), format!("{error:#}"));
                }
            }
        }
        Self::from_parts(config, providers, problems)
    }

    fn from_parts(
        config: SourcesConfig,
        providers: HashMap<SourceId, Arc<dyn Provider>>,
        problems: HashMap<SourceId, String>,
    ) -> Self {
        let active = config
            .active
            .as_ref()
            .filter(|id| providers.contains_key(*id))
            .cloned()
            .or_else(|| {
                config
                    .sources
                    .iter()
                    .map(|source| &source.id)
                    .find(|id| providers.contains_key(*id))
                    .cloned()
            });
        Self {
            config,
            providers,
            problems,
            active,
        }
    }

    pub fn active(&self) -> Option<Arc<dyn Provider>> {
        self.active
            .as_ref()
            .and_then(|id| self.providers.get(id))
            .cloned()
    }

    pub fn active_id(&self) -> Option<&SourceId> {
        self.active.as_ref()
    }

    pub fn provider(&self, id: &SourceId) -> Option<Arc<dyn Provider>> {
        self.providers.get(id).cloned()
    }

    pub fn config_for(&self, id: &SourceId) -> Option<&SourceConfig> {
        self.config.source(id)
    }

    pub fn local_root(&self, id: &SourceId) -> Option<&str> {
        self.config.source(id)
            .filter(|source| source.kind == SourceKind::Local)
            .map(|source| source.server.as_str())
    }

    /// Whether the service's name alone may not say which source it is: a Subsonic server, or
    /// one of several accounts with the same service.
    fn ambiguous(&self, kind: SourceKind) -> bool {
        kind == SourceKind::Subsonic || self.config.sources.iter().filter(|s| s.kind == kind).count() > 1
    }

    pub fn any_ambiguous(&self) -> bool {
        self.config.sources.iter().any(|s| self.ambiguous(s.kind))
    }

    /// What the sidebar calls the active source: its service, never whose account or server
    /// it is, unless `named` asks for that where the service alone may not tell.
    pub fn active_label(&self, named: bool) -> Option<String> {
        let info = self.list().into_iter().find(|info| info.active)?;
        Some(if named && self.ambiguous(info.kind) { info.name } else { info.kind.name().into() })
    }

    pub fn list(&self) -> Vec<SourceInfo> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for source in &self.config.sources {
            *counts.entry(source.name()).or_default() += 1;
        }
        self.config
            .sources
            .iter()
            .map(|source| {
                let name = source.name();
                let name = match counts.get(&name) {
                    Some(count) if *count > 1 => format!("{}@{name}", source.user),
                    _ => name,
                };
                SourceInfo {
                    id: source.id.clone(),
                    name,
                    kind: source.kind,
                    active: self.active.as_ref() == Some(&source.id),
                    problem: self.problems.get(&source.id).cloned(),
                }
            })
            .collect()
    }

    /// The Subsonic server, user and key flag the Subsonic form starts from.
    pub fn prefill(&self) -> Option<(String, String, bool)> {
        self.config
            .active_source()
            .filter(|source| source.kind == SourceKind::Subsonic)
            .or_else(|| {
                self.config
                    .sources
                    .iter()
                    .find(|source| source.kind == SourceKind::Subsonic)
            })
            .map(|source| (source.server.clone(), source.user.clone(), source.api_key))
    }

    /// The login form's starting values for one source, when it is still stored.
    pub fn prefill_for(&self, id: &SourceId) -> Option<(String, String, bool)> {
        self.config
            .source(id)
            .map(|source| (source.server.clone(), source.user.clone(), source.api_key))
    }

    /// Removes every source whose secret could not be read.
    pub fn remove_unavailable(&mut self) -> Result<()> {
        let ids: Vec<SourceId> = self.problems.keys().cloned().collect();
        for id in ids {
            self.remove(&id)?;
        }
        Ok(())
    }

    /// Makes `id` active and remembers the choice. An unavailable source cannot be activated.
    pub fn set_active(&mut self, id: &SourceId) -> bool {
        if !self.providers.contains_key(id) {
            return false;
        }
        self.active = Some(id.clone());
        self.config.active = Some(id.clone());
        if let Err(error) = self.config.save() {
            eprintln!("sources: cannot save the active source: {error:#}");
        }
        true
    }

    /// Adds or updates a source, checks it, and makes it active.
    pub fn add(&mut self, config: SourceConfig, secret: &str) -> Result<Arc<dyn Provider>> {
        let provider = build_provider(&config, secret)?;
        provider.ping()?;
        self.persist_login(config, secret, provider)
    }

    /// Computes the final unique [`SourceId`] a newly added source would receive, so a
    /// provider constructed and verified on a background thread already targets its final id.
    pub fn unique_source_id(&self, kind: SourceKind, server: &str, user: &str) -> SourceId {
        SourceConfig::unique_id(kind, server, user, &self.config.sources)
    }

    /// The browser/device flow has already checked the account on a worker.
    /// Only the UI owning the live attempt may call this commit step.
    pub fn accept_login(&mut self, mut config: SourceConfig, secret: String) -> Result<()> {
        config.id = SourceConfig::unique_id(config.kind, &config.server, &config.user, &self.config.sources);
        if config.kind == SourceKind::Spotify {
            config.set_secret(&secret)?;
            anyhow::ensure!(config.secret()? == secret, "Could not verify Spotify credentials");
        }
        let provider = build_provider(&config, &secret)?;
        self.persist_login(config, &secret, provider)?;
        Ok(())
    }

    /// Commits a login whose [`Provider`] was already constructed and verified on a worker,
    /// avoiding a second provider instance (and duplicate cookie rotation for YouTube Music).
    pub fn accept_verified_login(
        &mut self,
        config: SourceConfig,
        secret: String,
        provider: Arc<dyn Provider>,
    ) -> Result<()> {
        debug_assert_eq!(provider.id(), &config.id);
        debug_assert_eq!(provider.kind(), config.kind);
        self.persist_login(config, &secret, provider)?;
        Ok(())
    }

    fn persist_login(&mut self, config: SourceConfig, secret: &str, provider: Arc<dyn Provider>) -> Result<Arc<dyn Provider>> {
        if !matches!(config.kind, SourceKind::Spotify | SourceKind::Local) {
            config.set_secret(secret)?;
        }
        let mut updated = self.config.clone();
        updated.upsert(config.clone());
        updated.active = Some(config.id.clone());
        updated.save()?;
        self.config = updated;
        self.providers.insert(config.id.clone(), provider.clone());
        self.problems.remove(&config.id);
        self.active = Some(config.id);
        Ok(provider)
    }

    /// Updates an existing YouTube Music source to point at another channel under the same
    /// login, reusing the already verified [`Provider`] instance.
    pub fn switch_youtube_channel_with(
        &mut self,
        id: &SourceId,
        label: String,
        secret: String,
        provider: Arc<dyn Provider>,
    ) -> Result<()> {
        let mut config = self
            .config
            .source(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("That YouTube Music source was removed"))?;
        anyhow::ensure!(
            config.kind == SourceKind::YouTube,
            "Only YouTube Music sources can switch channels"
        );
        config.label = Some(label);
        debug_assert_eq!(provider.id(), &config.id);
        self.persist_login(config, &secret, provider)?;
        Ok(())
    }

    /// Removes a source and its secret; the next available source becomes active at runtime.
    pub fn remove(&mut self, id: &SourceId) -> Result<()> {
        if let Some(source) = self.config.source(id).cloned() {
            if source.kind == SourceKind::Spotify {
                crate::spotify::sign_out(&source.user);
                crate::soloist::forget(id);
            }
            if source.kind == SourceKind::Local {
                if let Some(provider) = self.providers.get(id) { provider.before_removal(); }
                crate::local::forget(&source.id);
            }
            if source.kind == SourceKind::YouTube {
                crate::youtube::forget(&source.id);
            }
            source.forget_secret().ok();
        }
        let mut updated = self.config.clone();
        updated.remove(id);
        if !updated.sources.iter().any(|s| s.kind == SourceKind::YouTube) {
            crate::youtube_webview::wipe_profile();
        }
        updated.save()?;
        self.config = updated;
        self.providers.remove(id);
        self.problems.remove(id);
        if self.active.as_ref() == Some(id) {
            self.active = self
                .config
                .sources
                .iter()
                .map(|source| &source.id)
                .find(|id| self.providers.contains_key(*id))
                .cloned();
        }
        Ok(())
    }

    /// Adds a folder on this PC as a source, scanning it first. Blocking.
    pub fn add_local(&mut self, folder: &std::path::Path) -> Result<Arc<dyn Provider>> {
        let folder = folder.display().to_string();
        let mut config = SourceConfig::new(SourceKind::Local, "", "", false);
        config.server = folder.clone();
        config.id = SourceConfig::unique_id(SourceKind::Local, &folder, "", &self.config.sources);
        let name = std::path::Path::new(&folder)
            .file_name()
            .map_or(folder.clone(), |n| n.to_string_lossy().into_owned());
        self.add(config.with_label(name), "")
    }

    /// Signs a Subsonic server in, replacing the same server/user if it was stored before.
    pub fn sign_in_subsonic(
        &mut self,
        server: &str,
        user: &str,
        secret: &str,
        api_key: bool,
    ) -> Result<Arc<dyn Provider>> {
        let config = self.subsonic_config(server, user, api_key);
        self.add(config, secret)
    }

    pub fn subsonic_config(&self, server: &str, user: &str, api_key: bool) -> SourceConfig {
        let mut config = SourceConfig::new(SourceKind::Subsonic, server, user, api_key);
        config.id = SourceConfig::unique_id(
            SourceKind::Subsonic,
            &config.server,
            user,
            &self.config.sources,
        );
        config
    }
}

/// Builds the provider a stored source describes. Constructors do no network work.
pub fn build_provider(config: &SourceConfig, secret: &str) -> Result<Arc<dyn Provider>> {
    match config.kind {
        SourceKind::Subsonic => Ok(Arc::new(SubsonicProvider::new(config, secret.to_string())?)),
        SourceKind::Tidal => Ok(Arc::new(TidalProvider::new(config, secret.to_string())?)),
        SourceKind::Spotify => Ok(Arc::new(SpotifyProvider::new(config)?)),
        SourceKind::Local => Ok(Arc::new(LocalProvider::new(config)?)),
        SourceKind::YouTube => Ok(Arc::new(crate::youtube::YouTubeProvider::new(
            config, secret,
        )?)),
        SourceKind::AppleMusic => Ok(Arc::new(crate::apple::AppleMusicProvider::new(
            config, secret,
        )?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{
        Album, AlbumId, AlbumList, Artist, ArtistId, AudioStream, CoverKey, Genre, ItemRef,
        LibraryShape, SearchResults, Track, TrackId,
    };

    struct Stub(SourceId);

    impl Provider for Stub {
        fn id(&self) -> &SourceId {
            &self.0
        }

        fn kind(&self) -> SourceKind {
            SourceKind::Subsonic
        }

        fn name(&self) -> &str {
            "stub"
        }

        fn shape(&self) -> LibraryShape {
            LibraryShape::Catalog
        }

        fn ping(&self) -> Result<()> {
            Ok(())
        }

        fn albums(&self, _: AlbumList) -> Result<Vec<Album>> {
            Ok(Vec::new())
        }

        fn album(&self, _: &AlbumId) -> Result<(Album, Vec<Track>)> {
            Ok((Album::default(), Vec::new()))
        }

        fn artists(&self) -> Result<Vec<Artist>> {
            Ok(Vec::new())
        }

        fn artist_albums(&self, _: &ArtistId) -> Result<Vec<Album>> {
            Ok(Vec::new())
        }

        fn genres(&self) -> Result<Vec<Genre>> {
            Ok(Vec::new())
        }

        fn search(&self, _: &str) -> Result<SearchResults> {
            Ok(SearchResults::default())
        }

        fn starred(&self) -> Result<SearchResults> {
            Ok(SearchResults::default())
        }

        fn set_rating(&self, _: &AlbumId, _: u8) -> Result<()> {
            Ok(())
        }

        fn set_starred(&self, _: ItemRef<'_>, _: bool) -> Result<()> {
            Ok(())
        }

        fn scrobble(&self, _: &TrackId, _: bool) -> Result<()> {
            Ok(())
        }

        fn cover(&self, _: &CoverKey, _: u32) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }

        fn audio(&self, _: &Track) -> Result<AudioStream> {
            Ok(AudioStream {
                length: None,
                format: "wav".into(),
                body: Box::new(std::io::empty()),
                reopen: None,
                live: false,
            })
        }
    }

    fn source(host: &str) -> SourceConfig {
        SourceConfig::new(SourceKind::Subsonic, host, "omar", false)
    }

    fn providers(ids: &[&SourceId]) -> HashMap<SourceId, Arc<dyn Provider>> {
        ids.iter()
            .map(|id| {
                (
                    (*id).clone(),
                    Arc::new(Stub((*id).clone())) as Arc<dyn Provider>,
                )
            })
            .collect()
    }

    #[test]
    fn active_falls_back_when_the_configured_source_is_missing() {
        let (a, b) = (source("https://a.example"), source("https://b.example"));
        let config = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(b.id.clone()),
            ..Default::default()
        };
        let sources = Sources::from_parts(config, providers(&[&a.id]), HashMap::new());
        assert_eq!(sources.active_id(), Some(&a.id));
        assert_eq!(sources.active().unwrap().id(), &a.id);
    }

    #[test]
    fn a_missing_secret_does_not_block_the_other_sources() {
        let (a, b) = (source("https://a.example"), source("https://b.example"));
        let config = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(a.id.clone()),
            ..Default::default()
        };
        let problems = HashMap::from([(b.id.clone(), "no secret".to_owned())]);
        let sources = Sources::from_parts(config, providers(&[&a.id]), problems);
        assert_eq!(sources.active_id(), Some(&a.id));
        let listed = sources.list();
        assert!(listed.iter().any(|info| info.id == a.id && info.active));
        assert!(
            listed
                .iter()
                .any(|info| info.id == b.id && info.problem.as_deref() == Some("no secret"))
        );
    }

    #[test]
    fn duplicate_hosts_show_the_user() {
        let a = source("https://a.example");
        let mut b = source("https://a.example");
        b.user = "someone".into();
        b.id = SourceConfig::derive_id(SourceKind::Subsonic, "https://a.example", "someone");
        let config = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(a.id.clone()),
            ..Default::default()
        };
        let sources = Sources::from_parts(config, providers(&[&a.id, &b.id]), HashMap::new());
        let names: Vec<String> = sources.list().into_iter().map(|info| info.name).collect();
        assert_eq!(names, ["omar@a.example", "someone@a.example"]);
    }

    #[test]
    fn the_sidebar_keeps_accounts_and_servers_private() {
        let spotify = |user| SourceConfig { label: Some(format!("{user}'s name")), ..SourceConfig::new(SourceKind::Spotify, "", user, false) };
        let (server, one, two) = (source("https://a.example"), spotify("one"), spotify("two"));
        let label = |sources: &[&SourceConfig], named| {
            let config = SourcesConfig {
                sources: sources.iter().map(|s| (*s).clone()).collect(),
                active: Some(sources[0].id.clone()),
                ..Default::default()
            };
            Sources::from_parts(config, providers(&[&sources[0].id]), HashMap::new()).active_label(named).unwrap()
        };
        assert_eq!(label(&[&server], false), "Subsonic");
        assert_eq!(label(&[&server], true), "a.example");
        assert_eq!(label(&[&one, &two], false), "Spotify");
        assert_eq!(label(&[&one, &two], true), "one's name");
        assert_eq!(label(&[&one, &server], true), "Spotify", "the only Spotify account needs no name");
    }

    #[test]
    fn provider_lookup_uses_the_source_id() {
        let (a, b) = (source("https://a.example"), source("https://b.example"));
        let config = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(a.id.clone()),
            ..Default::default()
        };
        let sources = Sources::from_parts(config, providers(&[&a.id, &b.id]), HashMap::new());
        assert!(sources.provider(&a.id).is_some());
        assert!(sources.provider(&b.id).is_some());
        assert!(sources.provider(&SourceId::new("missing")).is_none());
    }

    /// Live-tests starring and unstarring a non-saved album across every configured streaming
    /// source (`Tidal`, `Spotify`, `AppleMusic`, `YouTube`).
    #[test]
    #[ignore = "hits live streaming APIs; temporarily stars and unstars one album per service"]
    fn live_streaming_star_album() -> Result<()> {
        use anyhow::Context as _;
        let cfg = SourcesConfig::load().context("loading sources config")?;
        let mut failures = Vec::new();
        for kind in [
            SourceKind::Tidal,
            SourceKind::Spotify,
            SourceKind::AppleMusic,
            SourceKind::YouTube,
        ] {
            let Some(sc) = cfg.sources.iter().find(|s| s.kind == kind) else {
                eprintln!("[{kind:?}] not configured, skipping");
                continue;
            };
            let outcome: Result<String> = (|| {
                let secret = if kind == SourceKind::Spotify {
                    String::new()
                } else {
                    sc.secret()?
                };
                let provider = build_provider(sc, &secret)?;
                let saved = provider.albums(AlbumList::All)?;
                let saved_ids: std::collections::HashSet<&str> =
                    saved.iter().map(|a| a.id.id.as_str()).collect();
                let found = provider.search("Daft Punk Discovery")?.albums;
                let target = found
                    .into_iter()
                    .find(|a| !saved_ids.contains(a.id.id.as_str()))
                    .context("no unstarred album found in search")?;
                provider
                    .set_starred(ItemRef::Album(&target.id), true)
                    .with_context(|| format!("starring '{}' ({})", target.name, target.id.id))?;
                provider
                    .set_starred(ItemRef::Album(&target.id), false)
                    .with_context(|| format!("unstarring '{}' ({})", target.name, target.id.id))?;
                Ok(format!(
                    "saved={}, star+unstar OK on '{}' (id={})",
                    saved.len(),
                    target.name,
                    target.id.id
                ))
            })();
            match outcome {
                Ok(msg) => eprintln!("[{kind:?}] PASS: {msg}"),
                Err(err) => {
                    eprintln!("[{kind:?}] FAIL: {err:#}");
                    failures.push(format!("{kind:?}: {err:#}"));
                }
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "streaming album star failures:\n{}",
            failures.join("\n")
        );
        Ok(())
    }
}
