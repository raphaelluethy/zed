use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use chrono::Utc;
use serde_json::{Map, Value, json};

const MAX_SURFACES: usize = 8;
const MAX_COMPONENTS: usize = 128;
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
const MAX_ACTION_BYTES: usize = 16 * 1024;
const MAX_DEPTH: usize = 16;

#[derive(Clone, Default)]
pub(super) struct Session {
    pub(super) surfaces: BTreeMap<String, Surface>,
}

#[derive(Clone)]
pub(super) struct Surface {
    pub(super) components: Arc<BTreeMap<String, Value>>,
    model: Arc<Value>,
    model_bytes: usize,
    version: &'static str,
}

impl Session {
    pub(super) fn apply(&mut self, message: Value) -> Result<String> {
        let Value::Object(mut envelope) = message else {
            bail!("Expected an A2UI message");
        };
        let version = match envelope.remove("version").as_ref().and_then(Value::as_str) {
            Some("1.0" | "v1.0") => "1.0",
            Some("v0.9.1") => "v0.9.1",
            Some("v0.9") => "v0.9",
            _ => bail!("Unsupported A2UI version"),
        };
        ensure!(envelope.len() == 1, "Expected one A2UI operation");
        let (operation, body) = envelope.into_iter().next().context("Missing operation")?;
        let Value::Object(mut fields) = body else {
            bail!("Invalid operation");
        };
        let surface_id = identifier(&fields, "surfaceId")?.to_owned();
        if operation == "createSurface" {
            ensure!(
                !self.surfaces.contains_key(&surface_id),
                "Duplicate surface"
            );
            ensure!(self.surfaces.len() < MAX_SURFACES, "Too many surfaces");
            if version != "1.0" {
                ensure!(fields.contains_key("catalogId"), "Missing catalogId");
                ensure!(
                    !fields.contains_key("components") && !fields.contains_key("dataModel"),
                    "Inline creation requires A2UI 1.0"
                );
            }
            check_catalog(fields.get("catalogId"), version)?;
            ensure!(
                fields
                    .get("sendDataModel")
                    .is_none_or(|value| value.as_bool() == Some(false)),
                "Sharing the full data model is unsupported"
            );
            let model = fields.remove("dataModel").unwrap_or_else(|| json!({}));
            ensure!(model.is_object(), "Expected a data model object");
            let mut surface = Surface {
                components: Arc::default(),
                model_bytes: model_size(&model, 0)?,
                model: Arc::new(model),
                version,
            };
            if let Some(components) = fields.remove("components") {
                surface.update_components(components)?;
            }
            self.surfaces.insert(surface_id.clone(), surface);
        } else {
            let surface = self
                .surfaces
                .get_mut(&surface_id)
                .context("Unknown surface")?;
            ensure!(surface.version == version, "Surface version changed");
            match operation.as_str() {
                "updateComponents" => {
                    surface.update_components(
                        fields.remove("components").context("Missing components")?,
                    )?;
                }
                "updateDataModel" => {
                    let mut value = fields.remove("value");
                    if version == "1.0" {
                        ensure!(value.is_some(), "Missing data model value");
                        value = value.filter(|value| !value.is_null());
                    }
                    let path = match fields.get("path") {
                        Some(path) => path.as_str().context("Invalid model path")?,
                        None => "/",
                    };
                    surface.update_model(path, value)?;
                }
                "deleteSurface" => {
                    self.surfaces.remove(&surface_id);
                }
                _ => bail!("Unsupported A2UI operation"),
            }
        }
        Ok(surface_id)
    }
}

impl Surface {
    fn update_components(&mut self, components: Value) -> Result<()> {
        let Value::Array(components) = components else {
            bail!("Expected a component list");
        };
        ensure!(
            (1..=MAX_COMPONENTS).contains(&components.len()),
            "Invalid component count"
        );
        for component in components {
            let fields = component.as_object().context("Invalid component")?;
            let id = identifier(fields, "id")?;
            identifier(fields, "component")?;
            check_catalog(fields.get("@catalogId"), self.version)?;
            check_value(&component, 0, true)?;
            Arc::make_mut(&mut self.components).insert(id.to_owned(), component);
        }
        ensure!(
            self.components.len() <= MAX_COMPONENTS,
            "Too many components"
        );
        ensure!(
            serde_json::to_vec(self.components.as_ref())?.len() <= MAX_DOCUMENT_BYTES,
            "Component list too large"
        );
        Ok(())
    }

    pub(super) fn binding_path<'a>(&self, value: &'a Value) -> Option<&'a str> {
        let key = if self.version == "1.0" {
            "@path"
        } else {
            "path"
        };
        let binding = value.as_object()?;
        let path = binding.get(key)?.as_str()?;
        (binding.len() == 1 && valid_path(path)).then_some(path)
    }

    pub(super) fn resolve<'a>(&'a self, value: &'a Value) -> Option<&'a Value> {
        if value.get("path").is_none() && value.get("@path").is_none() {
            return Some(value);
        }
        match self.binding_path(value)? {
            "/" | "" => Some(&self.model),
            path => self.model.pointer(path),
        }
    }

    pub(super) fn input_matches(&self, path: &str, value: &Value) -> bool {
        // An editor reset after a rejected edit emits Edited, including when
        // the original binding was absent and displayed as empty text.
        match self.model.pointer(path) {
            Some(current) => current == value,
            None => value.as_str() == Some(""),
        }
    }

    pub(super) fn set(&mut self, path: &str, value: Value) -> Result<()> {
        self.update_model(path, Some(value))
    }

    fn update_model(&mut self, path: &str, value: Option<Value>) -> Result<()> {
        ensure!(valid_path(path), "Invalid model path");
        let model = match (path, value) {
            ("" | "/", value) => value.unwrap_or_else(|| json!({})),
            // Avoid reserializing the whole model on each keystroke in a bound field.
            (_, Some(value)) if self.model.pointer(path).is_some() => {
                let previous = Arc::make_mut(&mut self.model)
                    .pointer_mut(path)
                    .context("Missing model value")?;
                let bytes = self.model_bytes - serde_json::to_vec(previous)?.len()
                    + model_size(&value, path.matches('/').count())?;
                ensure!(bytes <= MAX_DOCUMENT_BYTES, "Data model too large");
                *previous = value;
                self.model_bytes = bytes;
                return Ok(());
            }
            (_, value) => {
                let mut model = self.model.as_ref().clone();
                update_at(&mut model, path, value)?;
                model
            }
        };
        self.model_bytes = model_size(&model, 0)?;
        self.model = Arc::new(model);
        Ok(())
    }

    pub(super) fn action(&self, surface_id: &str, component_id: &str) -> Result<Value> {
        let button = self
            .components
            .get(component_id)
            .context("Missing button")?;
        ensure!(
            button.get("component").and_then(Value::as_str) == Some("Button"),
            "Expected a button"
        );
        let event = button
            .pointer("/action/event")
            .and_then(Value::as_object)
            .context("Expected a button event")?;
        let name = identifier(event, "name")?;
        let mut context = Map::new();
        if let Some(fields) = event.get("context") {
            // Many bindings can point to the same large subtree. Bound the expansion before cloning.
            let mut remaining = MAX_ACTION_BYTES;
            for (key, value) in fields.as_object().context("Invalid event context")? {
                let resolved = self.resolve(value).context("Unresolved event binding")?;
                remaining = remaining
                    .checked_sub(key.len() + serde_json::to_vec(resolved)?.len())
                    .context("Action too large")?;
                context.insert(key.clone(), resolved.clone());
            }
        }
        let mut action = json!({
            "name": name,
            "surfaceId": surface_id,
            "sourceComponentId": component_id,
            "timestamp": Utc::now().to_rfc3339(),
            "context": context,
        });
        if let Some(message) = event.get("userMessage") {
            ensure!(self.version == "1.0", "Unsupported userMessage");
            let message = self
                .resolve(message)
                .and_then(Value::as_str)
                .context("Invalid userMessage")?;
            action
                .as_object_mut()
                .context("Invalid action")?
                .insert("userMessage".into(), message.into());
        }
        let envelope = json!({"version": self.version, "action": action});
        ensure!(
            serde_json::to_vec(&envelope)?.len() <= MAX_ACTION_BYTES,
            "Action too large"
        );
        Ok(envelope)
    }
}

fn check_catalog(catalog: Option<&Value>, version: &str) -> Result<()> {
    if let Some(catalog) = catalog {
        let supported = match version {
            "1.0" => catalog == "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            _ => {
                catalog == "https://a2ui.org/specification/v0_9/catalogs/basic/catalog.json"
                    || catalog
                        == "https://a2ui.org/specification/v0_9_1/catalogs/basic/catalog.json"
            }
        };
        ensure!(supported, "Unsupported A2UI catalog");
    }
    Ok(())
}

fn model_size(value: &Value, depth: usize) -> Result<usize> {
    check_value(value, depth, false)?;
    let size = serde_json::to_vec(value)?.len();
    ensure!(size <= MAX_DOCUMENT_BYTES, "Data model too large");
    Ok(size)
}

fn identifier<'a>(fields: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        .with_context(|| format!("Invalid {key}"))
}

fn check_value(value: &Value, depth: usize, component: bool) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "A2UI value nested too deeply");
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if component
                    && matches!(
                        key.as_str(),
                        "@call" | "call" | "functionCall" | "@checks" | "checks"
                    )
                {
                    bail!("Functions and validation checks are unsupported");
                }
                check_value(value, depth + 1, component)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                check_value(value, depth + 1, component)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn valid_path(path: &str) -> bool {
    path.is_empty()
        || (path.starts_with('/')
            && path.len() <= 1024
            && path.matches('/').count() <= MAX_DEPTH
            && path
                .split('~')
                .skip(1)
                .all(|rest| rest.starts_with(['0', '1'])))
}

fn update_at(model: &mut Value, path: &str, value: Option<Value>) -> Result<()> {
    let mut current = model;
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(segment) = segments.next() {
        let key = segment.replace("~1", "/").replace("~0", "~");
        let last = segments.peek().is_none();
        current = match current {
            Value::Object(fields) => {
                if last {
                    if let Some(value) = value {
                        fields.insert(key, value);
                    } else {
                        fields.remove(&key);
                    }
                    return Ok(());
                }
                if value.is_none() && !fields.contains_key(&key) {
                    return Ok(());
                }
                fields.entry(key).or_insert_with(|| json!({}))
            }
            Value::Array(values) => {
                let index = key.parse::<usize>().context("Invalid array index")?;
                ensure!(
                    index.to_string() == key && index < values.len(),
                    "Invalid array index"
                );
                if last && value.is_none() {
                    values.remove(index);
                    return Ok(());
                }
                values.get_mut(index).context("Invalid array index")?
            }
            _ => bail!("Expected a data model object or array"),
        };
    }
    *current = value.context("Missing model value")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_components_and_surface_lifetime() -> Result<()> {
        let mut session = Session::default();
        let create = json!({"version":"1.0","createSurface":{
            "surfaceId":"first", "components":[{"id":"root","component":"Card","child":"text"}]
        }});
        assert_eq!(session.apply(create.clone())?, "first");
        assert!(session.apply(create.clone()).is_err());
        session.apply(json!({"version":"1.0","createSurface":{"surfaceId":"second"}}))?;
        for text in ["one", "two"] {
            session.apply(json!({"version":"1.0","updateComponents":{
                "surfaceId":"first","components":[{"id":"text","component":"Text","text":text}]
            }}))?;
        }
        let surface = session
            .surfaces
            .get("first")
            .context("Missing first surface")?;
        assert!(surface.components.contains_key("root"));
        assert_eq!(
            surface
                .components
                .get("text")
                .and_then(|component| component.get("text")),
            Some(&json!("two"))
        );
        session.apply(json!({"version":"1.0","deleteSurface":{"surfaceId":"first"}}))?;
        assert!(session.surfaces.contains_key("second"));
        assert!(!session.surfaces.contains_key("first"));
        assert!(
            session
                .apply(json!({"version":"1.0","updateDataModel":{"surfaceId":"first","value":{}}}))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn model_updates_and_edits_resolve_at_click_time() -> Result<()> {
        let mut session = Session::default();
        session.apply(json!({"version":"1.0","createSurface":{
            "surfaceId":"order", "dataModel":{"items":[{"a/b~c":4}], "extra":"private"},
            "components":[{"id":"submit","component":"Button","child":"label",
                "action":{"event":{"name":"order","context":{
                    "count":{"@path":"/items/0/a~1b~0c"}, "confirm":{"@path":"/options/confirm"}, "code":"abc"
                }}}}]
        }}))?;
        session.apply(json!({"version":"1.0","updateDataModel":{
            "surfaceId":"order","path":"/items/0/a~1b~0c","value":9
        }}))?;
        let surface = session.surfaces.get_mut("order").context("Missing order")?;
        surface.set("/options/confirm", json!(true))?;
        let message = surface.action("order", "submit")?;
        let timestamp = message
            .pointer("/action/timestamp")
            .and_then(Value::as_str)
            .context("Missing timestamp")?;
        chrono::DateTime::parse_from_rfc3339(timestamp)?;
        assert_eq!(
            message,
            json!({"version":"1.0","action":{
                "surfaceId":"order", "sourceComponentId":"submit", "name":"order", "timestamp":timestamp,
                "context":{"count":9, "confirm":true, "code":"abc"}
            }})
        );
        Ok(())
    }

    #[test]
    fn versioned_bindings_and_data_deletion() -> Result<()> {
        for (version, binding, deletion) in [
            (
                "1.0",
                json!({"@path":"/key"}),
                json!({"surfaceId":"form","path":"/key","value":null}),
            ),
            (
                "v0.9.1",
                json!({"path":"/key"}),
                json!({"surfaceId":"form","path":"/key"}),
            ),
            (
                "v0.9",
                json!({"path":"/key"}),
                json!({"surfaceId":"form","path":"/key"}),
            ),
        ] {
            let mut session = Session::default();
            let catalog = if version == "1.0" {
                "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"
            } else {
                "https://a2ui.org/specification/v0_9/catalogs/basic/catalog.json"
            };
            session.apply(
                json!({"version":version,"createSurface":{"surfaceId":"form","catalogId":catalog}}),
            )?;
            session.apply(json!({"version":version,"updateDataModel":{"surfaceId":"form","value":{"key":true}}}))?;
            assert_eq!(
                session
                    .surfaces
                    .get("form")
                    .and_then(|surface| surface.resolve(&binding)),
                Some(&json!(true))
            );
            session.apply(json!({"version":version,"updateDataModel":deletion}))?;
            assert_eq!(
                session
                    .surfaces
                    .get("form")
                    .and_then(|surface| surface.resolve(&binding)),
                None
            );
        }
        Ok(())
    }

    #[test]
    fn unsupported_or_ambiguous_messages_are_rejected() {
        let mut session = Session::default();
        for message in [
            json!({"version":"1.0","createSurface":{"surfaceId":"a"},"deleteSurface":{"surfaceId":"a"}}),
            json!({"version":"unknown","createSurface":{"surfaceId":"a"}}),
            json!({"version":"1.0","createSurface":{"surfaceId":"a","catalogId":"https://example.com"}}),
            json!({"version":"1.0","createSurface":{"surfaceId":"a","sendDataModel":true}}),
            json!({"version":"1.0","callRendererFunction":{"surfaceId":"a"}}),
            json!({"version":"1.0","createSurface":{"surfaceId":"a","components":[
                {"id":"root","component":"Text","text":{"@call":"openUrl","args":{"url":"file:///etc"}}}
            ]}}),
        ] {
            assert!(session.apply(message).is_err());
            assert!(session.surfaces.is_empty());
        }
    }

    #[test]
    fn limits_survive_multiple_messages_and_local_edits() -> Result<()> {
        let mut session = Session::default();
        for index in 0..MAX_SURFACES {
            session
                .apply(json!({"version":"1.0","createSurface":{"surfaceId":index.to_string()}}))?;
        }
        assert!(
            session
                .apply(json!({"version":"1.0","createSurface":{"surfaceId":"extra"}}))
                .is_err()
        );
        session.apply(
            json!({"version":"1.0","updateComponents":{"surfaceId":"0","components":[
                {"id":"submit","component":"Button","action":{"event":{"name":"send","context":{
                    "one":{"@path":"/text"},"two":{"@path":"/text"}
                }}}}
            ]}}),
        )?;
        let surface = session.surfaces.get_mut("0").context("Missing surface")?;
        surface.set("/text", json!("x".repeat(MAX_ACTION_BYTES / 2)))?;
        assert!(surface.action("0", "submit").is_err());
        surface.set("/list", json!(["initial"]))?;
        for path in [
            "/list/01",
            "/list/999999999",
            "relative",
            "/~2",
            &"/a".repeat(MAX_DEPTH + 1),
        ] {
            assert!(surface.set(path, json!(true)).is_err());
        }
        assert!(
            surface
                .set("/list/0", json!("x".repeat(MAX_DOCUMENT_BYTES)))
                .is_err()
        );
        assert_eq!(
            surface.resolve(&json!({"@path":"/list/0"})),
            Some(&json!("initial"))
        );
        Ok(())
    }
}
