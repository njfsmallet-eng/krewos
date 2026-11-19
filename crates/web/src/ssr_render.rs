//! SSR rendering helper for integration tests (`Owner` required with hydration-enabled Leptos).

use leptos::IntoView;
use leptos::prelude::RenderHtml;
use reactive_graph::owner::Owner;

/// Render a view to HTML inside a reactive [`Owner`] (workspace / hydration-safe).
pub fn ssr_render_to_html<V, F>(view: F) -> String
where
    V: IntoView + 'static,
    F: FnOnce() -> V,
{
    Owner::new().with(|| view().into_view().to_html())
}
