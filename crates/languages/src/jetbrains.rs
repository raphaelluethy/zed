use std::{path::PathBuf, sync::Arc};

use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use futures::{FutureExt, lock::OwnedMutexGuard};
use gpui::AsyncApp;
use language::{
    DynLspInstaller, LanguageName, LanguageRegistry, LanguageServerBinaryLocations, LspAdapter,
    LspAdapterDelegate, Toolchain,
};
use lsp::{LanguageServerBinary, LanguageServerBinaryOptions, LanguageServerName};
use project::lsp_store::language_server_settings;
use serde_json::{Value, json};

pub(crate) fn register(languages: &LanguageRegistry) {
    for product in ["goland", "intellij"] {
        let adapter = Arc::new(JetBrainsLspAdapter { product });
        languages.register_available_lsp_adapter(adapter.name(), adapter);
    }
}

struct JetBrainsLspAdapter {
    product: &'static str,
}

impl JetBrainsLspAdapter {
    fn command(&self) -> LanguageServerBinary {
        // Both distributions use the same executable name, so a PATH lookup by
        // basename could launch the other product.
        let path = format!(
            "~/.local/share/lsp-mcp/servers/{}/server/bin/intellij-server{}",
            self.product,
            std::env::consts::EXE_SUFFIX
        );
        LanguageServerBinary {
            path: path.into(),
            arguments: vec!["--stdio".into()],
            env: None,
        }
    }

    async fn installed_command(
        &self,
        delegate: &dyn LspAdapterDelegate,
        options: LanguageServerBinaryOptions,
    ) -> Result<LanguageServerBinary> {
        let mut command = self.command();
        command.path = delegate.resolve_relative_path(command.path);
        ensure!(
            options.allow_path_lookup && delegate.which(command.path.as_os_str()).await.is_some(),
            "Could not find an executable at {}. Zed cannot install {}. \
             Check system binary lookup or set lsp.{}.binary.path to your launcher \
             and binary.arguments to [\"--stdio\"].",
            command.path.display(),
            self.product,
            self.product
        );
        Ok(command)
    }
}

#[async_trait(?Send)]
impl DynLspInstaller for JetBrainsLspAdapter {
    fn get_language_server_command(
        self: Arc<Self>,
        delegate: Arc<dyn LspAdapterDelegate>,
        _: Option<Toolchain>,
        options: LanguageServerBinaryOptions,
        _: OwnedMutexGuard<Option<(bool, LanguageServerBinary)>>,
        _: AsyncApp,
    ) -> LanguageServerBinaryLocations {
        async move {
            (
                self.installed_command(delegate.as_ref(), options).await,
                None,
            )
        }
        .boxed_local()
    }

    async fn try_fetch_server_binary(
        &self,
        _: &Arc<dyn LspAdapterDelegate>,
        _: PathBuf,
        _: bool,
        _: &mut AsyncApp,
    ) -> Result<LanguageServerBinary> {
        bail!(
            "Zed cannot install {}. Configure an existing JetBrains language server.",
            self.product
        )
    }
}

#[async_trait(?Send)]
impl LspAdapter for JetBrainsLspAdapter {
    fn name(&self) -> LanguageServerName {
        LanguageServerName::new_static(self.product)
    }

    fn is_opt_in_for(&self, _: &LanguageName) -> bool {
        true
    }

    async fn workspace_configuration(
        self: Arc<Self>,
        delegate: &Arc<dyn LspAdapterDelegate>,
        _: Option<Toolchain>,
        _: Option<lsp::Uri>,
        cx: &mut AsyncApp,
    ) -> Result<Value> {
        Ok(cx.update(|cx| {
            language_server_settings(delegate.as_ref(), &self.name(), cx)
                .and_then(|settings| settings.settings.clone())
                .unwrap_or_else(|| json!({}))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn jetbrains_servers_require_explicit_selection(cx: &mut gpui::App) {
        let languages = LanguageRegistry::test(cx.background_executor().clone());
        register(&languages);

        for (language, server) in [
            ("Go", "goland"),
            ("Java", "intellij"),
            ("Kotlin", "intellij"),
        ] {
            let language = LanguageName::from(language);
            let name = LanguageServerName::from(server);
            assert!(languages.lsp_adapters(&language).is_empty());
            assert!(
                languages
                    .load_available_lsp_adapter(&name)
                    .is_some_and(|adapter| {
                        adapter.name() == name && adapter.is_opt_in_for(&language)
                    })
            );
        }
    }

    #[test]
    fn jetbrains_commands_use_product_specific_binaries_over_stdio() {
        for product in ["goland", "intellij"] {
            let command = JetBrainsLspAdapter { product }.command();
            assert_eq!(
                command.path,
                PathBuf::from("~/.local/share/lsp-mcp/servers")
                    .join(product)
                    .join("server/bin")
                    .join(format!("intellij-server{}", std::env::consts::EXE_SUFFIX))
            );
            assert_eq!(command.arguments, ["--stdio"]);
            assert!(command.env.is_none());
        }
    }
}
