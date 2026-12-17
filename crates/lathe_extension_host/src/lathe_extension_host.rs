mod bindings;
mod imports;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context as _, Result, bail};
pub use bindings::v1::lathe::extension::buffers;
pub use bindings::{Bindings, Linkers, with_bindings};
use futures::channel::{mpsc, oneshot};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApiVersion {
    V0_1,
    V0_2,
}

impl ApiVersion {
    pub fn parse(section: &[u8]) -> Result<Self> {
        match section {
            [0, 0, 0, 1, _, _] => Ok(Self::V0_1),
            [0, 0, 0, 2, 0, 0] => Ok(Self::V0_2),
            _ => bail!("invalid or unsupported lathe:api-version"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
pub enum Capability {
    #[serde(rename = "buffer:read")]
    BufferRead,
    #[serde(rename = "buffer:write")]
    BufferWrite,
    #[serde(rename = "events:open")]
    EventsOpen,
    #[serde(rename = "events:save")]
    EventsSave,
    #[serde(rename = "events:change")]
    EventsChange,
    #[serde(rename = "ui:status")]
    UiStatus,
    #[serde(rename = "ui:prompt")]
    UiPrompt,
    #[serde(rename = "tasks:spawn")]
    TasksSpawn,
    #[serde(rename = "ui:views")]
    UiViews,
    #[serde(rename = "ui:decorations")]
    UiDecorations,
    #[serde(rename = "diagnostics:read")]
    DiagnosticsRead,
    #[serde(rename = "agent:threads")]
    AgentThreads,
    #[serde(rename = "workspace:read")]
    WorkspaceRead,
    #[serde(rename = "workspace:write")]
    WorkspaceWrite,
    #[serde(rename = "workspace:manage")]
    WorkspaceManage,
}

pub fn declared_capabilities(manifest: &str) -> Result<BTreeSet<Capability>> {
    #[derive(Deserialize)]
    struct Manifest {
        #[serde(default)]
        id: String,
        #[serde(default)]
        lathe_capabilities: Vec<String>,
    }

    let manifest: Manifest = toml::from_str(manifest).context("invalid extension.toml")?;
    let mut declared = BTreeSet::new();
    for name in manifest.lathe_capabilities {
        let value = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(&name);
        match Capability::deserialize(value) {
            // Accept SDK manifests without offering a grant we cannot honor.
            Ok(Capability::WorkspaceManage) => continue,
            Ok(capability) => {
                declared.insert(capability);
            }
            Err(_) => log::warn!(
                "extension {}: ignoring unknown Lathe capability {name:?}",
                manifest.id
            ),
        }
    }
    Ok(declared)
}

pub trait Hooks: Send + Sync {
    fn grants(&self) -> &Grants;

    fn load_grants(&self, _extension_id: &Arc<str>, _source: &Path) -> Result<()> {
        Ok(())
    }

    fn request_permission(&self, _extension_id: &Arc<str>, _capability: Capability) {}
}

/// A host may load extensions before the UI registers its hooks.
pub type HookHandle = Arc<OnceLock<Arc<dyn Hooks>>>;

#[derive(Default)]
pub struct Grants(RwLock<BTreeMap<Arc<str>, BTreeSet<Capability>>>);

impl Grants {
    pub fn set(&self, extension_id: Arc<str>, mut capabilities: BTreeSet<Capability>) {
        capabilities.remove(&Capability::WorkspaceManage);
        let mut grants = self.0.write();
        if capabilities.is_empty() {
            grants.remove(&extension_id);
        } else {
            grants.insert(extension_id, capabilities);
        }
    }

    pub fn allows(&self, extension_id: &str, capability: Capability) -> bool {
        self.0
            .read()
            .get(extension_id)
            .is_some_and(|set| set.contains(&capability))
    }
}

impl Hooks for Grants {
    fn grants(&self) -> &Grants {
        self
    }
}

pub type Slot = Option<Box<State>>;

pub type Requests = mpsc::UnboundedSender<Request>;
pub type Reply<T> = oneshot::Sender<Result<T>>;

pub enum Request {
    Read(Reply<Option<buffers::BufferSnapshot>>),
    Edit(u64, Vec<buffers::BufferEdit>, Reply<()>),
    Select(u64, Vec<buffers::ByteRange>, Reply<()>),
}

#[derive(Debug)]
pub struct Contributions {
    pub commands: BTreeMap<Arc<str>, Arc<str>>,
    pub declared: BTreeSet<Capability>,
}

pub struct State {
    version: ApiVersion,
    extension_id: Arc<str>,
    source: Option<PathBuf>,
    declared: BTreeSet<Capability>,
    logged_denials: BTreeSet<Capability>,
    commands: Option<BTreeMap<Arc<str>, Arc<str>>>,
    pub hooks: HookHandle,
    pub in_command: bool,
    pub requests: Option<Requests>,
    bindings: Option<Bindings>,
}

impl State {
    pub fn new(
        version: ApiVersion,
        extension_id: Arc<str>,
        source: Option<PathBuf>,
        manifest: &str,
        hooks: HookHandle,
    ) -> Result<Box<Self>> {
        Ok(Box::new(Self {
            version,
            extension_id,
            source,
            declared: declared_capabilities(manifest)?,
            logged_denials: BTreeSet::new(),
            commands: Some(BTreeMap::new()),
            hooks,
            in_command: false,
            requests: None,
            bindings: None,
        }))
    }

    pub fn finish_initialization(&mut self) -> Arc<Contributions> {
        Arc::new(Contributions {
            commands: self.commands.take().unwrap_or_default(),
            declared: self.declared.clone(),
        })
    }

    pub fn load_grants(&self) -> Result<()> {
        if !self.declared.is_empty()
            && let Some(source) = &self.source
            && let Some(hooks) = self.hooks.get()
        {
            hooks.load_grants(&self.extension_id, source)?;
        }
        Ok(())
    }

    pub fn require(&mut self, capability: Capability) -> Result<(), String> {
        if capability == Capability::WorkspaceManage {
            return Err("unsupported".into());
        }
        if self.declared.contains(&capability)
            && let Some(hooks) = self.hooks.get()
        {
            if hooks.grants().allows(&self.extension_id, capability) {
                return Ok(());
            }
            if self.in_command {
                hooks.request_permission(&self.extension_id, capability);
            }
        }
        if !self.in_command && self.logged_denials.insert(capability) {
            log::error!(
                "extension {}: denied {capability:?} outside a command",
                self.extension_id
            );
        }
        Err(format!("permission denied: {capability:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Capability::{BufferRead, BufferWrite, WorkspaceManage};

    #[test]
    fn api_version_requires_the_published_wire_format() -> Result<()> {
        assert_eq!(ApiVersion::parse(&[0, 0, 0, 1, 0, 0])?, ApiVersion::V0_1);
        assert_eq!(ApiVersion::parse(&[0, 0, 0, 1, 1, 5])?, ApiVersion::V0_1);
        assert_eq!(ApiVersion::parse(&[0, 0, 0, 2, 0, 0])?, ApiVersion::V0_2);
        assert!(ApiVersion::parse(&[0, 0, 0, 2, 0, 1]).is_err());
        assert!(ApiVersion::parse(&[0, 0, 0, 3, 0, 0]).is_err());
        assert!(ApiVersion::parse(b"0.2.0-alpha.5").is_err());
        Ok(())
    }

    #[test]
    fn grants_must_match_both_the_extension_and_its_declarations() -> Result<()> {
        let manifest = r#"
            id = "sample"
            lathe_capabilities = ["buffer:read", "buffer:read", "workspace:manage", "unknown"]
        "#;
        assert_eq!(
            declared_capabilities(manifest)?,
            BTreeSet::from([BufferRead])
        );
        assert!(declared_capabilities("id = 'sample'")?.is_empty());
        assert!(declared_capabilities("lathe_capabilities = [123]").is_err());

        let hooks = HookHandle::default();
        let grants = Arc::new(Grants::default());
        let mut state = State::new(
            ApiVersion::V0_2,
            "sample".into(),
            Some("sample".into()),
            manifest,
            hooks.clone(),
        )?;
        assert!(state.require(BufferRead).is_err());
        assert!(hooks.set(grants.clone()).is_ok());
        grants.set("other".into(), [BufferRead].into());
        assert!(state.require(BufferRead).is_err());
        grants.set(
            "sample".into(),
            [BufferRead, BufferWrite, WorkspaceManage].into(),
        );
        assert_eq!(state.require(BufferRead), Ok(()));
        assert!(state.require(BufferWrite).is_err());
        assert_eq!(state.require(WorkspaceManage), Err("unsupported".into()));
        assert!(!grants.allows("sample", WorkspaceManage));

        let mut headless = State::new(
            ApiVersion::V0_2,
            "sample".into(),
            Some("sample".into()),
            manifest,
            HookHandle::default(),
        )?;
        assert!(headless.require(BufferRead).is_err());
        grants.set("sample".into(), BTreeSet::new());
        assert!(state.require(BufferRead).is_err());
        Ok(())
    }
}
