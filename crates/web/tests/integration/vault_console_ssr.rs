use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, ShellBootstrap, VaultRequestItemView, VaultSecretRequestView,
};
use krewos_web::cosmos::{cosmos_html, stream_html};
use krewos_web::persona::{Hue, Persona};
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::vault::{
    UI_VAULT_PATH, VaultConsoleModel, VaultSecretItemView, vault_console_html,
};

fn sample_bootstrap(view: CosmosView) -> ShellBootstrap {
    let agent = |id: &str, name: &str| AgentListItem {
        id: id.into(),
        name: name.into(),
        title: "Navigator".into(),
        description: "Guides the crew".into(),
        persona: Persona::derived_from_seed(id),
    };
    ShellBootstrap {
        view,
        agents: vec![agent("helios", "Helios"), agent("nyx", "Nyx")],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: "Bridge".into(),
            member_ids: vec!["helios".into(), "nyx".into()],
        }],
        ..Default::default()
    }
}

#[test]
fn cosmos_renders_vault_station_under_routines_and_modal_dialog() {
    let mut bootstrap = sample_bootstrap(CosmosView::Field);
    bootstrap.vault_secrets_count = 2;
    let html = cosmos_html(&bootstrap);

    let routines_pos = html
        .find("data-circles-routines")
        .expect("Meridian must include Routines station");
    let vault_pos = html
        .find("data-circles-vault")
        .expect("Meridian must include Vault station");
    let logout_pos = html
        .find("action=\"/logout\"")
        .expect("Meridian must include Sign out form");

    assert!(
        routines_pos < vault_pos && vault_pos < logout_pos,
        "Vault station must sit directly under Routines and above Sign out in the Meridian"
    );
    assert!(
        html.contains("data-vault-dialog")
            && !html.contains("data-vault-fullscreen")
            && !html.contains("data-vault-fullscreen-toggle")
            && !html.contains("⤢ Expand")
            && !html.contains("⤡ Restore"),
        "main.cosmos must include the Frameless Split Vault dialog without obsolete Expand/Restore controls"
    );
    assert!(
        html.contains(&format!("data-vault-ui-path=\"{UI_VAULT_PATH}\"")),
        "dialog must point to the /ui/vault fragment route"
    );
    assert!(
        html.contains("data-vault-console"),
        "dialog must include the Vault console"
    );
    assert_eq!(
        bootstrap.vault_tool_activity(),
        (None, None),
        "stored secrets at rest must not highlight the Vault station"
    );
    assert!(
        !html.contains("data-vault-meridian-state") && !html.contains("data-vault-pending-agents"),
        "Vault console must not carry a pending-agents attribute or legacy meridian-state when no secret request is pending"
    );

    let mut field_pending = sample_bootstrap(CosmosView::Field);
    field_pending
        .pending_vault_request_agent_ids
        .insert("helios".into());
    assert_eq!(
        field_pending.vault_tool_activity(),
        (None, None),
        "Field view must keep Vault station quiet even when an agent has a pending secret request"
    );
    let field_pending_html = cosmos_html(&field_pending);
    assert!(
        field_pending_html.contains("data-vault-pending-agents=\"helios\""),
        "Vault console must expose pending secret request agent IDs on data-vault-pending-agents"
    );

    let mut intimate_helios = sample_bootstrap(CosmosView::Intimate("helios".into()));
    intimate_helios
        .pending_vault_request_agent_ids
        .insert("helios".into());
    let helios_hue = intimate_helios
        .agent("helios")
        .expect("helios")
        .persona
        .hue()
        .get();
    assert_eq!(
        intimate_helios.vault_tool_activity(),
        (Some("busy"), Some(helios_hue)),
        "pending secret request for Helios must highlight Vault in Helios intimate view"
    );

    let mut intimate_nyx = sample_bootstrap(CosmosView::Intimate("nyx".into()));
    intimate_nyx
        .pending_vault_request_agent_ids
        .insert("helios".into());
    assert_eq!(
        intimate_nyx.vault_tool_activity(),
        (None, None),
        "pending secret request for Helios must NOT highlight Vault in Nyx intimate view"
    );
}

#[test]
fn vault_console_renders_encrypted_metadata_and_patches_in_place() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = VaultConsoleModel {
        filter_scope: String::new(),
        secrets: vec![VaultSecretItemView {
            id: "vs_1".into(),
            scope: "agent:helios".into(),
            scope_label: "Helios".into(),
            scope_hue: Hue::try_from(42).ok(),
            name: "STRIPE_API_KEY".into(),
            label: "Stripe Live Key".into(),
            description: Some("Read-only billing key".into()),
            updated_label: "2026-11-02 · 16:00 UTC".into(),
        }],
        notice: None,
    };

    let html = vault_console_html(&bootstrap, &model);
    assert!(
        !html.contains("<span class=\"genesis__eyebrow\">Vault</span>"),
        "Vault header must omit the redundant uppercase 'Vault' eyebrow so agent pills align with Terminal"
    );
    assert!(html.contains("$STRIPE_API_KEY"));
    assert!(html.contains("data-vault-filter=\"agent:helios\""));
    assert!(html.contains("data-vault-filter=\"agent:nyx\""));
    assert!(
        !html.contains("data-vault-filter=\"\"") && !html.contains("data-vault-filter=\"crew\""),
        "Vault header must only offer per-agent tabs without All or Crew pills"
    );
    assert!(
        !html.contains("data-vault-input-scope"),
        "Vault form must not include a Scope selector dropdown"
    );
    assert!(
        !html.contains("routines__target-badge"),
        "Vault secret rows must not repeat the redundant agent badge"
    );
    assert!(
        !html.contains("data-vault-input-target-path")
            && !html.contains("data-secret-target-path")
            && !html.contains("vault__path-badge")
            && !html.contains(".config/stripe/key"),
        "Vault console must not render a Path field or path badge"
    );
    assert!(html.contains("Read-only billing key"));
    assert!(!html.contains("••••••••••••"));
    assert!(!html.contains("Zero-Knowledge Secrets"));
    assert!(
        html.contains("data-vault-select=\"vs_1\"")
            && !html.contains("data-vault-rotate")
            && html.contains("data-vault-delete-ask")
            && html.contains("data-vault-delete-yes=\"vs_1\"")
            && html.contains("data-vault-form-id"),
        "clickable secret row, hidden form id, and two-step delete controls must be rendered without a redundant edit icon button"
    );

    let name_pos = html
        .find("data-vault-input-name")
        .expect("Variable input must exist");
    assert!(
        html.contains("placeholder=\"API_KEY\""),
        "Variable input must use the sober API_KEY placeholder"
    );
    let value_pos = html
        .find("data-vault-input-value")
        .expect("Value input must exist");
    let desc_pos = html
        .find("data-vault-input-description")
        .expect("Description textarea must exist");
    assert!(
        name_pos < value_pos && value_pos < desc_pos,
        "Vault form must order Variable on row 1, Value on row 2, and Description on row 3"
    );
    assert!(
        html[..desc_pos + 40].contains("<textarea")
            && html.contains("class=\"routines__textarea vault__description-input\""),
        "Description field must be a multi-line textarea"
    );

    let css = krewos_web::styles::APP_CSS;
    let vault_form_rule = css
        .split(".vault__form {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".vault__form rule");
    let vault_body_rule = css
        .split(".vault__form .routines__form-body {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".vault__form .routines__form-body rule");
    assert!(
        vault_form_rule.contains("max-width: 540px;")
            && vault_body_rule.contains("flex: 0 0 auto;")
            && css.contains(".vault__form .routines__form-footer")
            && css.contains(".vault__form .routines__field")
            && css.contains("flex: 0 0 auto;")
            && css.contains("background: var(--bg-recessed);"),
        "Vault Secret form must cap width at 540px, keep Save/Clear directly beneath Description, and recess input fields with --bg-recessed"
    );
    assert!(
        !css.contains("-webkit-text-security") && !css.contains("text-security:"),
        "Vault CSS must not use -webkit-text-security (which WebKit flags as a password field for login autofill)"
    );
    assert!(
        css.contains("font-family: \"KrewosVaultMask\"")
            && css.contains("data:font/ttf;base64,")
            && css.contains("font-family: \"KrewosVaultMask\", var(--font-mono);")
            && css.contains(".vault__secret-input::placeholder"),
        "Vault CSS must mask secret inputs via the embedded KrewosVaultMask font while keeping placeholders in var(--font-mono)"
    );
    assert!(
        !html.contains("name=\"vault_env_var\"")
            && !html.contains("name=\"target_path\"")
            && !html.contains("name=\"vault_secret_payload\"")
            && !html.contains("name=\"description\"")
            && !html.contains("name=\"secret_id\""),
        "Vault form inputs must omit name attributes so browser heuristics do not pair Path + Value as login credentials"
    );
    assert!(
        html.contains("data-1p-ignore=\"true\"")
            && html.contains("data-lpignore=\"true\"")
            && html.contains("data-bwignore=\"true\"")
            && html.contains("data-form-type=\"other\"")
            && html.contains("autocorrect=\"off\"")
            && html.contains("autocapitalize=\"off\""),
        "Vault form and inputs must carry autofill and password-manager suppression attributes"
    );

    let vault_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "95_vault.js")
        .map(|(_, src)| *src)
        .expect("95_vault.js module");
    assert!(
        !vault_js.contains("consoleEl.replaceWith(next)")
            && vault_js.contains("copyAttributes(next, consoleEl)")
            && vault_js.contains("consoleEl.replaceChildren("),
        "refreshVault must patch .vault__console in place without replacing the container element"
    );
    assert!(
        vault_js.contains("loadVaultSecretIntoForm")
            && vault_js.contains("getJson(")
            && vault_js.contains("reply.json.secret.value")
            && !vault_js.contains("data-vault-fullscreen-toggle")
            && !vault_js.contains("data-vault-fullscreen")
            && vault_js.contains("syncOrbitPause")
            && !css.contains("data-vault-fullscreen"),
        "editing a secret must fetch its decrypted value on demand, and Vault must use Frameless Split without obsolete fullscreen toggles"
    );
}

#[test]
fn stream_renders_inline_vault_request_card_with_password_inputs_and_actions() {
    let mut bootstrap = sample_bootstrap(CosmosView::Intimate("helios".into()));
    bootstrap.pending_secret_requests = vec![VaultSecretRequestView {
        id: "vreq_42".into(),
        agent_id: "helios".into(),
        prompt: Some("Please provide your Stripe and Webhook keys to configure billing.".into()),
        items: vec![
            VaultRequestItemView {
                name: "STRIPE_API_KEY".into(),
                label: "Stripe Secret Key".into(),
                description: Some("Starts with sk_live_".into()),
                required: true,
            },
            VaultRequestItemView {
                name: "STRIPE_WEBHOOK_SECRET".into(),
                label: "Webhook Signing Secret (optional)".into(),
                description: None,
                required: false,
            },
        ],
    }];

    let html = stream_html(&bootstrap);
    assert!(html.contains("data-vault-request-card"));
    assert!(html.contains("data-vault-request-id=\"vreq_42\""));
    assert!(html.contains("Please provide your Stripe and Webhook keys to configure billing."));
    assert!(html.contains("data-vault-request-input=\"STRIPE_API_KEY\""));
    assert!(html.contains("data-vault-request-input=\"STRIPE_WEBHOOK_SECRET\""));
    let (_, after_stripe) = html
        .split_once("data-vault-request-input=\"STRIPE_API_KEY\"")
        .expect("stripe input");
    let (stripe_tag_rest, _) = after_stripe.split_once('>').expect("stripe tag close");
    assert!(
        stripe_tag_rest.contains("required"),
        "required secret item must render with `required`: {stripe_tag_rest}"
    );
    let (_, after_webhook) = html
        .split_once("data-vault-request-input=\"STRIPE_WEBHOOK_SECRET\"")
        .expect("webhook input");
    let (webhook_tag_rest, _) = after_webhook.split_once('>').expect("webhook tag close");
    assert!(
        !webhook_tag_rest.contains("required"),
        "optional secret item (`required: false`) must not render `required`: {webhook_tag_rest}"
    );
    assert!(html.contains("data-vault-masked=\"true\""));
    assert!(html.contains("autocomplete=\"off\""));
    assert!(
        stripe_tag_rest.contains("data-1p-ignore=\"true\"")
            && stripe_tag_rest.contains("data-lpignore=\"true\"")
            && stripe_tag_rest.contains("data-bwignore=\"true\"")
            && stripe_tag_rest.contains("data-form-type=\"other\"")
            && stripe_tag_rest.contains("autocapitalize=\"off\""),
        "inline secret request input must carry autofill and password-manager suppression attributes: {stripe_tag_rest}"
    );
    assert!(html.contains("data-vault-request-submit"));
    assert!(html.contains("data-vault-request-decline"));
    assert!(
        !html.contains("data-vault-request-scope") && !html.contains("All Crew"),
        "inline request_secret card must not offer a scope selector"
    );
    assert!(
        html.contains("data-stream-empty=\"false\""),
        "a stream with a pending secret request card is not empty"
    );
}
