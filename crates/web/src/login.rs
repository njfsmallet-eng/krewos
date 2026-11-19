//! The login ritual: 3D cosmic sky, obsidian glass station, pole star at the crown, Sora labels,
//! and dark horizon fields — preloading the 3D engine before entering the workspace.

use leptos::prelude::*;

use crate::constellation::{FIELD_ELEVATION, FIELD_MIN_EXTENT, SUN_DIAMETER};
use crate::meridian::{FAVICON_PATH, MONO_FONT_PATH, TEXT_FONT_PATH, inscription};
use crate::orrery::{
    ORRERY_LOADER_NOSCRIPT_CSS, THREE_CORE_PATH, THREE_MODULE_PATH, orrery_loader,
};
use crate::persona::{Persona, PersonaTraits};
use crate::shell_progressive::shell_progressive_script_element;
use crate::ssr_render::ssr_render_to_html;
use crate::styles;

/// Default seed for the `/login` 3D Sun when no primary agent exists yet.
pub const DEFAULT_LOGIN_SUN_SEED: &str = "krewos-pole";

/// Default scene manifest for `/login` when no primary agent exists yet (`Hue 180` balanced).
pub const LOGIN_ORRERY_SCENE: &str = concat!(
    r#"{"rings":[],"agents":["#,
    r#"{"id":"helios","name":"KrewOS","title":"","href":"/login","rank":"sun","body":"star","#,
    r#""seed":"krewos-pole","hue":180,"energy":0.5,"warmth":0.5,"rigor":0.5,"state":"idle","#,
    r#""diameter":1.4,"hoop":false,"drift":0.0,"orbit":null}"#,
    r#"],"circles":[],"whispers":[]}"#
);

/// Build the `/login` 3D scene manifest from the crew's primary agent persona (or `Hue 180`
/// `PersonaTraits::BALANCED` when the crew has no primary agent yet).
pub fn login_orrery_scene_json(sun_persona: Option<&Persona>) -> String {
    let default_persona = Persona::new(DEFAULT_LOGIN_SUN_SEED, PersonaTraits::BALANCED);
    let persona = sun_persona.unwrap_or(&default_persona);
    serde_json::json!({
        "rings": [],
        "agents": [{
            "id": "helios",
            "name": "KrewOS",
            "title": "",
            "href": "/login",
            "rank": "sun",
            "body": "star",
            "seed": persona.seed(),
            "hue": persona.hue().get(),
            "energy": persona.energy().unit(),
            "warmth": persona.warmth().unit(),
            "rigor": persona.rigor().unit(),
            "state": "idle",
            "diameter": SUN_DIAMETER,
            "hoop": false,
            "drift": 0.0,
            "orbit": serde_json::Value::Null,
        }],
        "circles": [],
        "whispers": [],
    })
    .to_string()
}

/// Fixed alert banner shown when a sign-in attempt is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginAlert {
    InvalidCredentials,
    RateLimited,
    Unavailable,
}

impl LoginAlert {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidCredentials => "invalid_credentials",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "authentication_unavailable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidCredentials => "Credentials were not recognized.",
            Self::RateLimited => "Too many sign-in attempts. Wait a minute before trying again.",
            Self::Unavailable => "Authentication is temporarily unavailable.",
        }
    }
}

/// Full HTML document for `/login` using the default balanced Helios persona (`Hue 180`).
pub fn login_page(alert: Option<LoginAlert>, username: &str) -> impl IntoView + use<> {
    login_page_with_sun(alert, username, None)
}

/// Full HTML document for `/login`, adopting the crew's primary agent persona if one exists
/// (or `PersonaTraits::BALANCED` with `Hue 180` otherwise).
pub fn login_page_with_sun(
    alert: Option<LoginAlert>,
    username: &str,
    sun_persona: Option<&Persona>,
) -> impl IntoView + use<> {
    let invalid = matches!(alert, Some(LoginAlert::InvalidCredentials));
    let has_username = !username.trim().is_empty();
    let username_value = username.to_string();
    let sun_hue = sun_persona.map_or(PersonaTraits::BALANCED.hue.get(), |p| p.hue().get());
    let scene_json = login_orrery_scene_json(sun_persona);
    let alert_view = alert.map(|alert| {
        view! {
            <p class="login__error" role="alert" data-login-error=alert.code()>
                {alert.message()}
            </p>
        }
    });
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>"Sign in — KrewOS"</title>
                <link rel="icon" href=FAVICON_PATH type="image/svg+xml"/>
                <link
                    rel="preload"
                    href=TEXT_FONT_PATH
                    r#as="font"
                    type="font/ttf"
                    crossorigin=""
                />
                <link
                    rel="preload"
                    href=MONO_FONT_PATH
                    r#as="font"
                    type="font/ttf"
                    crossorigin=""
                />
                <link rel="modulepreload" href=THREE_MODULE_PATH/>
                <link rel="modulepreload" href=THREE_CORE_PATH/>
                <style>{styles::APP_CSS}</style>
                <noscript><style>{ORRERY_LOADER_NOSCRIPT_CSS}</style></noscript>
            </head>
            <body data-shell-progressive="enabled">
                <main class="login" data-login style=format!("--sigil-hue:{sun_hue};")>
                    <section
                        class="field login__sky"
                        data-field
                        aria-hidden="true"
                        data-three-module=THREE_MODULE_PATH
                        data-orrery-elevation=format!("{:.2}", FIELD_ELEVATION.0)
                        data-orrery-extent=format!("{:.4}", FIELD_MIN_EXTENT)
                        data-orrery-scene=scene_json
                    ></section>
                    <div class="login__card">
                        <header class="login__header">
                            <h1 class="login__title">{inscription("KrewOS".to_string())}</h1>
                        </header>
                        {alert_view}
                        <form method="post" action="/login" class="login__form">
                            <label class="login__field login__field--username">
                                <span class="sr-only">"Username"</span>
                                <input
                                    type="text"
                                    name="username"
                                    value=username_value
                                    required
                                    autofocus=(!has_username).then_some("")
                                    autocomplete="username"
                                    placeholder="Username"
                                    aria-invalid=invalid.then_some("true")
                                />
                            </label>
                            <label class="login__field login__field--password">
                                <span class="sr-only">"Password"</span>
                                <input
                                    type="password"
                                    name="password"
                                    required
                                    autofocus=has_username.then_some("")
                                    maxlength="1024"
                                    autocomplete="current-password"
                                    placeholder="Password"
                                    aria-invalid=invalid.then_some("true")
                                />
                            </label>
                            <button type="submit" class="login__submit">
                                {inscription("Sign in".to_string())}
                            </button>
                        </form>
                    </div>
                </main>
                {orrery_loader(sun_hue)}
                {shell_progressive_script_element()}
            </body>
        </html>
    }
}

/// Server-rendered `/login` HTML string using the default balanced Helios persona (`Hue 180`).
pub fn login_page_html(alert: Option<LoginAlert>, username: &str) -> String {
    login_page_with_sun_html(alert, username, None)
}

/// Server-rendered `/login` HTML string with the crew's primary agent persona (or `Hue 180`).
pub fn login_page_with_sun_html(
    alert: Option<LoginAlert>,
    username: &str,
    sun_persona: Option<&Persona>,
) -> String {
    let username = username.to_string();
    let sun_persona = sun_persona.cloned();
    ssr_render_to_html(move || login_page_with_sun(alert, &username, sun_persona.as_ref()))
}
