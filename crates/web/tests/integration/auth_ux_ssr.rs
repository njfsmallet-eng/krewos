//! Login ritual and sign-out station: 3D cosmic sky, obsidian glass card, Sora labels, and inline alerts.

use krewos_domain::persona::{Hue, Persona, PersonaTraits, TraitLevel};
use krewos_web::login::{LoginAlert, login_page_html, login_page_with_sun_html};
use krewos_web::meridian::{FAVICON_PATH, TEXT_FONT_PATH};
use krewos_web::orrery::{THREE_CORE_PATH, THREE_MODULE_PATH};
use krewos_web::shell_progressive::{SHELL_PROGRESSIVE_SCRIPT_ID, SHELL_PROGRESSIVE_SCRIPT_PATH};
use krewos_web::styles::APP_CSS;

#[test]
fn login_page_shares_the_cosmos_head_fonts_favicon_and_tokens() {
    let html = login_page_html(None, "");
    assert!(html.starts_with("<!DOCTYPE html>"), "{html}");
    assert!(html.contains("<title>Sign in — KrewOS</title>"), "{html}");
    assert!(
        html.contains(&format!("href=\"{FAVICON_PATH}\"")),
        "favicon linked: {html}"
    );
    assert!(
        html.contains(&format!("href=\"{TEXT_FONT_PATH}\"")),
        "text font preloaded: {html}"
    );
    assert!(
        html.contains(&format!(
            "rel=\"modulepreload\" href=\"{THREE_MODULE_PATH}\""
        )) && html.contains(&format!("rel=\"modulepreload\" href=\"{THREE_CORE_PATH}\"")),
        "Three.js modules preloaded on /login to warm the 3D engine cache before sign-in: {html}"
    );
    assert!(
        html.contains("--void: #07080f") && html.contains(".login {"),
        "inline APP_CSS with login ritual styles: {html}"
    );
    assert!(
        html.contains(&format!("id=\"{SHELL_PROGRESSIVE_SCRIPT_ID}\""))
            && html.contains(&format!("src=\"{SHELL_PROGRESSIVE_SCRIPT_PATH}\"")),
        "login ritual links progressive bundle to wake its 3D cosmic backdrop: {html}"
    );
}

#[test]
fn login_ritual_features_3d_sky_obsidian_card_pole_star_fields_and_glyph_submit() {
    let html = login_page_html(None, "");
    assert!(html.contains("class=\"login\""), "{html}");
    assert!(
        html.contains("class=\"field login__sky\"")
            && html.contains("data-field")
            && html.contains(&format!("data-three-module=\"{THREE_MODULE_PATH}\""))
            && html.contains("data-orrery-scene=")
            && html.contains("&quot;rings&quot;:[]"),
        "live 3D cosmic sky stage behind the login station without orbital rings: {html}"
    );
    assert!(
        html.contains("class=\"login__card\""),
        "obsidian glass card frames the login station: {html}"
    );
    assert!(
        !html.contains("meridian__glyph--pole")
            && !html.contains("Multi-agent observatory")
            && html.contains("--sigil-hue:180;")
            && html.contains("&quot;hue&quot;:180"),
        "login card keeps a clean header without redundant pole star glyphs or subtitle, defaulting Helios to Hue 180 when no primary agent exists: {html}"
    );
    let primary_persona = Persona::new(
        "morgan",
        PersonaTraits {
            hue: Hue::try_from(28).expect("hue"),
            energy: TraitLevel::try_from(75).expect("energy"),
            warmth: TraitLevel::try_from(80).expect("warmth"),
            rigor: TraitLevel::try_from(60).expect("rigor"),
            body: None,
            moons: None,
            variant: None,
        },
    );
    let html_with_primary = login_page_with_sun_html(None, "", Some(&primary_persona));
    assert!(
        html_with_primary.contains("--sigil-hue:28;")
            && html_with_primary.contains("&quot;hue&quot;:28")
            && html_with_primary.contains("&quot;seed&quot;:&quot;morgan&quot;")
            && html_with_primary.contains("&quot;energy&quot;:0.75"),
        "login ritual adopts the primary agent's full Persona when present: {html_with_primary}"
    );
    assert!(
        html.contains("data-inscription=\"KrewOS\""),
        "heading inscription: {html}"
    );
    assert!(
        html.contains("method=\"post\"") && html.contains("action=\"/login\""),
        "same-origin POST form: {html}"
    );
    assert!(
        html.contains("name=\"username\"")
            && html.contains("autofocus")
            && html.contains("autocomplete=\"username\"")
            && html.contains("placeholder=\"Username\""),
        "username field focused by default when empty: {html}"
    );
    assert!(
        html.contains("name=\"password\"")
            && html.contains("type=\"password\"")
            && html.contains("autocomplete=\"current-password\"")
            && html.contains("maxlength=\"1024\"")
            && html.contains("placeholder=\"Password\""),
        "password field: {html}"
    );
    assert!(
        html.contains("class=\"login__submit\"") && html.contains("data-inscription=\"Sign in\""),
        "glyph + submit station: {html}"
    );
    let main = &html[html.find("<main").expect("main")..];
    assert!(
        !main.contains("role=\"alert\""),
        "no alert on initial visit: {main}"
    );
    assert!(
        !main.contains("aria-invalid=\"true\""),
        "fields are valid on initial visit: {main}"
    );
}

#[test]
fn login_page_renders_invalid_credentials_alert_and_escapes_preserved_username() {
    let html = login_page_html(
        Some(LoginAlert::InvalidCredentials),
        "owner\"><script>alert(1)</script>",
    );
    let main = &html[html.find("<main").expect("main")..];
    assert!(main.contains("role=\"alert\""), "{main}");
    assert!(
        main.contains(LoginAlert::InvalidCredentials.message()),
        "{main}"
    );
    assert!(
        main.contains("aria-invalid=\"true\""),
        "rejected credentials mark horizon inputs invalid for mc-shiver: {main}"
    );
    assert!(
        !html.contains("<script>alert(1)</script>"),
        "username must be HTML-escaped: {html}"
    );
    assert!(
        html.contains("owner&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;"),
        "preserved username is escaped in value attribute: {html}"
    );
}

#[test]
fn login_page_renders_rate_limited_alert() {
    let html = login_page_html(Some(LoginAlert::RateLimited), "owner");
    assert!(html.contains("role=\"alert\""), "{html}");
    assert!(html.contains(LoginAlert::RateLimited.message()), "{html}");
    assert!(html.contains("data-login-error=\"rate_limited\""), "{html}");
}

#[test]
fn login_and_sign_out_css_follow_obsidian_sora_and_meridian_conventions() {
    assert!(
        APP_CSS.contains(".login__card") && APP_CSS.contains("backdrop-filter: blur("),
        "login station is an obsidian glass card"
    );
    assert!(
        APP_CSS.contains(".login .inscription__plain")
            && APP_CSS.contains(".login .inscription::before"),
        "login labels always render in plain Sora"
    );
    assert!(
        APP_CSS.contains(".login__field input")
            && APP_CSS.contains("border: 1px solid rgb(255 255 255 / 0.1)")
            && APP_CSS.contains("border-radius: var(--radius-sm)"),
        "login inputs are rounded Obsidian Glass capsules with comfortable padding"
    );
    assert!(
        APP_CSS.contains(".login__field input:-webkit-autofill"),
        "browser autofill is styled to match the dark obsidian field"
    );
    assert!(
        APP_CSS.contains(".login__field input[aria-invalid=\"true\"]")
            && APP_CSS.contains("mc-shiver"),
        "rejected login shivers the field like Genesis / Circle rename"
    );
    assert!(
        APP_CSS.contains(".login__card")
            && APP_CSS.contains(".login__card::before")
            && APP_CSS.contains(".login__submit"),
        "login card features an airy borderless veil with a top horizon filament and dark submit button"
    );
    assert!(
        APP_CSS.contains(".circles__logout") && APP_CSS.contains(".circles__logout-button"),
        "sign-out station styled on the meridian"
    );
}
