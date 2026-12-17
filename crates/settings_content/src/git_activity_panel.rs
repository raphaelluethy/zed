use crate::{DockPosition, PixelSetting};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

#[with_fallible_options]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct GitActivityPanelSettingsContent {
    /// Where to dock Git Activity. Defaults to the bottom dock.
    pub dock: Option<DockPosition>,
    /// Initial height in the bottom dock or width in a side dock, in pixels.
    /// Defaults to 240.
    pub default_size: Option<PixelSetting>,
}
