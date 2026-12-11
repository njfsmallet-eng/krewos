#![recursion_limit = "256"]
#![forbid(unsafe_code)]

pub mod agents;
pub mod agents_model;
pub mod bootstrap;
pub mod browser;
pub mod composer;
pub mod constellation;
pub mod cosmos;
pub mod diff;
pub mod diff_engine;
pub mod group_threads;
pub mod login;
pub mod markdown;
pub mod meridian;
pub mod orrery;
pub mod permissions;
pub mod persona;
pub mod presence;
pub mod routines;
pub mod shell_progressive;
pub mod sigil;
pub mod ssr_render;
pub mod styles;
pub mod terminal;
pub mod vault;
pub mod workspace;

use bootstrap::ShellBootstrap;
use leptos::prelude::*;
use leptos_meta::{MetaTags, Title, provide_meta_context};
use leptos_router::{
    StaticSegment,
    components::{Route, Router, Routes},
};

/// HTML shell for SSR (served by Axum via `leptos_axum`).
pub fn shell(_options: leptos::config::LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <link rel="icon" href=meridian::FAVICON_PATH type="image/svg+xml"/>
                <link
                    rel="preload"
                    href=meridian::TEXT_FONT_PATH
                    r#as="font"
                    type="font/ttf"
                    crossorigin=""
                />
                <link
                    rel="preload"
                    href=meridian::MONO_FONT_PATH
                    r#as="font"
                    type="font/ttf"
                    crossorigin=""
                />
                <link rel="modulepreload" href=orrery::THREE_MODULE_PATH/>
                <link rel="modulepreload" href=orrery::THREE_CORE_PATH/>
                <link rel="stylesheet" href=terminal::XTERM_CSS_PATH/>
                <noscript><style>{orrery::ORRERY_LOADER_NOSCRIPT_CSS}</style></noscript>
                <MetaTags/>
            </head>
            <body data-shell-progressive="enabled">
                <App/>
                {crate::shell_progressive::shell_progressive_script_element()}
            </body>
        </html>
    }
}

#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();
    view! {
        <Title text="KrewOS"/>
        <style>
            {styles::APP_CSS}
        </style>
        <Router>
            <Routes fallback=|| view! { <p>"Not found"</p> }>
                <Route path=StaticSegment("") view=MainShell/>
            </Routes>
        </Router>
    }
}

#[component]
fn MainShell() -> impl IntoView {
    let bootstrap = use_context::<ShellBootstrap>().unwrap_or_default();
    let sun_hue = bootstrap
        .agents
        .first()
        .map_or(persona::PersonaTraits::BALANCED.hue.get(), |agent| {
            agent.persona.hue().get()
        });
    view! {
        {cosmos::cosmos(&bootstrap)}
        {orrery::orrery_loader(sun_hue)}
    }
}

#[cfg(test)]
mod authentication_tests {
    use leptos::prelude::*;

    #[test]
    fn sign_out_uses_a_same_origin_post_form_on_the_meridian_without_javascript() {
        let html = crate::cosmos::cosmos_html(&crate::bootstrap::ShellBootstrap::default());
        assert!(html.contains("action=\"/logout\""));
        assert!(html.contains("method=\"post\""));
        assert!(html.contains("data-inscription=\"Sign out\""));
        assert!(!html.contains("aria-label=\"Account\""));
    }

    #[test]
    fn main_shell_embeds_orrery_loader_with_helios_hue() {
        let mut bootstrap = crate::bootstrap::ShellBootstrap::default();
        bootstrap.agents.push(crate::agents_model::AgentListItem {
            id: "helios".into(),
            name: "Helios".into(),
            title: "Chief".into(),
            description: String::new(),
            persona: crate::persona::Persona::new(
                "helios",
                crate::persona::PersonaTraits {
                    hue: crate::persona::Hue::try_from(36).expect("hue"),
                    ..crate::persona::PersonaTraits::BALANCED
                },
            ),
        });
        let html = crate::ssr_render::ssr_render_to_html(move || {
            provide_context(bootstrap);
            view! { <crate::MainShell/> }
        });
        assert!(
            html.contains("<main")
                && html.contains("data-orrery-loader")
                && html.contains("--sigil-hue:36;"),
            "MainShell must render cosmos + orrery loader carrying Helios's hue: {html}"
        );
    }
}
