use anyhow::{Result, ensure};
use collections::HashMap;
use gpui::EventEmitter;
use lsp::{LanguageServerId, OneOf, Uri};
use serde::{Deserialize, Deserializer, de::Error as _};

use super::{DocumentFilterPattern, LspStore, PathStyle, path_with_slashes};

pub(super) const SYNC_METHOD: &str = "notebookDocument/sync";
pub const JUPYTER_NOTEBOOK_TYPE: &str = "jupyter-notebook";

pub struct NotebookSyncChanged;

impl EventEmitter<NotebookSyncChanged> for LspStore {}

#[derive(Debug, Default)]
pub(super) struct NotebookRegistrations {
    // An unnamed static registration can't be removed by client/unregisterCapability.
    options: HashMap<Option<String>, SyncOptions>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncOptions {
    id: Option<String>,
    notebook_selector: Vec<Selector>,
    #[serde(default)]
    save: bool,
}

#[derive(Debug, Deserialize)]
struct Selector {
    #[serde(default, deserialize_with = "present")]
    notebook: Option<OneOf<String, NotebookFilter>>,
    #[serde(default, deserialize_with = "present")]
    cells: Option<Vec<CellFilter>>,
}

#[derive(Debug, Deserialize)]
struct CellFilter {
    language: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NotebookFilter {
    #[serde(default, deserialize_with = "present")]
    notebook_type: Option<String>,
    #[serde(default, deserialize_with = "present")]
    scheme: Option<String>,
    #[serde(default, deserialize_with = "deserialize_pattern")]
    pattern: Option<DocumentFilterPattern>,
}

// A null selector component must not turn a restricted registration into a wildcard.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn deserialize_pattern<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DocumentFilterPattern>, D::Error> {
    let pattern = lsp::GlobPattern::deserialize(deserializer)?;
    DocumentFilterPattern::new(&pattern)
        .map(Some)
        .map_err(D::Error::custom)
}

impl Selector {
    fn matches_notebook(&self, uri: &Uri) -> bool {
        let matches_type = |name: &str| name == "*" || name == JUPYTER_NOTEBOOK_TYPE;
        match &self.notebook {
            None => true,
            Some(OneOf::Left(name)) => matches_type(name),
            Some(OneOf::Right(filter)) => {
                filter.notebook_type.as_deref().is_none_or(matches_type)
                    && filter.scheme.as_deref().is_none_or(|scheme| {
                        scheme == "*" || scheme.eq_ignore_ascii_case(uri.scheme())
                    })
                    && filter.pattern.as_ref().is_none_or(|pattern| {
                        uri.to_file_path().is_ok_and(|path| {
                            let style = PathStyle::local();
                            pattern
                                .matches(&path_with_slashes(&path.to_string_lossy(), style), style)
                        })
                    })
            }
        }
    }
}

pub struct NotebookSelection {
    pub cells: Vec<bool>,
    pub save: bool,
}

impl NotebookRegistrations {
    pub(super) fn register(
        &mut self,
        id: Option<String>,
        options: serde_json::Value,
    ) -> Result<()> {
        let mut options: SyncOptions = serde_json::from_value(options)?;
        for selector in &options.notebook_selector {
            ensure!(
                selector.notebook.is_some() || selector.cells.is_some(),
                "missing notebook or cells selector"
            );
            if let Some(OneOf::Right(filter)) = &selector.notebook {
                ensure!(
                    filter.notebook_type.is_some()
                        || filter.scheme.is_some()
                        || filter.pattern.is_some(),
                    "empty notebook filter"
                );
            }
        }
        self.options.insert(id.or(options.id.take()), options);
        Ok(())
    }

    pub(super) fn unregister(&mut self, id: &str) -> bool {
        self.options.remove(&Some(id.to_owned())).is_some()
    }

    fn select(&self, uri: &Uri, languages: &[String]) -> Option<NotebookSelection> {
        let mut selected = vec![false; languages.len()];
        let mut matched = false;
        let mut save = false;
        for options in self.options.values() {
            for selector in &options.notebook_selector {
                if !selector.matches_notebook(uri) {
                    continue;
                }
                let mut matches = false;
                if let Some(filters) = &selector.cells {
                    for (language, selected) in languages.iter().zip(&mut selected) {
                        if filters
                            .iter()
                            .any(|filter| filter.language == "*" || filter.language == *language)
                        {
                            *selected = true;
                            matches = true;
                        }
                    }
                } else {
                    selected.fill(true);
                    matches = true;
                }
                if matches {
                    matched = true;
                    save |= options.save;
                }
            }
        }
        matched.then_some(NotebookSelection {
            cells: selected,
            save,
        })
    }
}

impl LspStore {
    pub fn notebook_selection(
        &self,
        server_id: LanguageServerId,
        uri: &Uri,
        languages: &[String],
    ) -> Option<NotebookSelection> {
        self.as_local()?
            .language_server_dynamic_registrations
            .get(&server_id)?
            .notebooks
            .select(uri, languages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn combines_only_matching_notebook_and_cell_selectors() -> Result<()> {
        let mut registrations = NotebookRegistrations::default();
        registrations.register(None, json!({
            "notebookSelector": [
                {"notebook": "other"},
                {"notebook": {"scheme": "untitled"}},
                {"notebook": {"notebookType": "jupyter-notebook", "scheme": "file", "pattern": "**/demo/*.ipynb"},
                 "cells": [{"language": "python"}]}
            ]
        }))?;
        registrations.register(
            Some("markdown".into()),
            json!({
                "notebookSelector": [{"cells": [{"language": "markdown"}]}],
                "save": true
            }),
        )?;
        let demo = "file:///C:/demo/test.ipynb".parse()?;
        let other = "file:///C:/other/test.ipynb".parse()?;
        let languages = [
            "python".into(),
            "ruby".into(),
            "markdown".into(),
            "python".into(),
        ];
        let selected = registrations
            .select(&demo, &languages)
            .expect("both selectors");
        assert_eq!(selected.cells, [true, false, true, true]);
        assert!(selected.save);
        assert_eq!(
            registrations
                .select(&other, &languages)
                .expect("markdown only")
                .cells,
            [false, false, true, false]
        );
        assert!(registrations.select(&other, &["python".into()]).is_none());
        assert!(
            !registrations
                .select(&demo, &["python".into()])
                .expect("static only")
                .save
        );
        assert!(registrations.unregister("markdown"));
        assert!(!registrations.unregister("markdown"));
        assert!(
            !registrations
                .select(&demo, &languages)
                .expect("static remains")
                .save
        );
        assert!(registrations.select(&other, &languages).is_none());
        Ok(())
    }

    #[test]
    fn validates_before_replacing_and_supports_named_static_options() -> Result<()> {
        let mut registrations = NotebookRegistrations::default();
        let uri = "file:///C:/demo/test.ipynb".parse()?;
        registrations.register(
            None,
            json!({"id": "static", "notebookSelector": [{"notebook": "*"}]}),
        )?;
        assert!(registrations.select(&uri, &[]).is_some());
        assert!(registrations.unregister("static"));
        assert!(registrations.select(&uri, &[]).is_none());

        let id = Some("dynamic".to_string());
        registrations.register(
            id.clone(),
            json!({"notebookSelector": [{"cells": [{"language": "*"}]}]}),
        )?;
        assert!(registrations.select(&uri, &[]).is_none());
        for invalid in [
            json!({}),
            json!({"notebookSelector": [{}]}),
            json!({"notebookSelector": [{"notebook": {}}]}),
            json!({"notebookSelector": [{"notebook": {"pattern": "["}}]}),
            json!({"notebookSelector": [{"notebook": "*", "cells": null}]}),
            json!({"notebookSelector": [{"cells": [{}]}]}),
        ] {
            assert!(registrations.register(id.clone(), invalid).is_err());
        }
        assert!(registrations.select(&uri, &["python".into()]).is_some());
        registrations.register(id, json!({"notebookSelector": [{"notebook": "other"}]}))?;
        assert!(registrations.select(&uri, &["python".into()]).is_none());
        Ok(())
    }
}
