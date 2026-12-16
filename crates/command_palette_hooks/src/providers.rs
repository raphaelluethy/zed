use gpui::{Action, App, Global, SharedString};

use super::CommandPaletteFilter;

/// A named action contributed alongside the focused window's actions.
pub struct ProvidedCommand {
    /// The display and search label, including the provider's prefix.
    pub name: SharedString,
    /// The action to dispatch when the user selects this command.
    pub action: Box<dyn Action>,
}

#[derive(Default)]
struct Providers(Vec<fn(&App) -> &[ProvidedCommand]>);

impl Global for Providers {}

/// Register once per app. Providers replace their cached slice when commands change.
pub fn register_provider(provider: fn(&App) -> &[ProvidedCommand], cx: &mut App) {
    cx.default_global::<Providers>().0.push(provider);
}

/// Borrow visible commands in provider registration order.
pub fn provided_commands(cx: &App) -> impl Iterator<Item = &ProvidedCommand> {
    let filter = CommandPaletteFilter::try_global(cx);
    cx.try_global::<Providers>()
        .into_iter()
        .flat_map(|providers| &providers.0)
        .flat_map(|provider| provider(cx))
        .filter(move |command| !filter.is_some_and(|filter| filter.is_hidden(&*command.action)))
}
