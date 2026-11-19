//! Vault console (`<dialog data-vault-dialog>`, `/ui/vault`) and inline stream secret request cards
//! (`article.vault-card[data-vault-request-card]`).
//!
//! Secrets are encrypted at rest with ChaCha20-Poly1305 and never sent to LLM providers; initial SSR
//! and list views only expose metadata (`$NAME`, label, scope, description, and timestamp), while
//! selecting a secret in the Vault console loads its value on demand into the masked Value input
//! (`data-vault-masked="true"`, revealable via `Show`).

use leptos::prelude::*;

use crate::bootstrap::{
    ShellBootstrap, VaultRequestItemView, VaultSecretRequestView, query_escape,
};
use crate::meridian::{VAULT_GLYPH, inscription};
use crate::persona::Hue;
use crate::routines::format_routine_timestamp_ms;
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Fragment route returning `.vault__console`.
pub const UI_VAULT_PATH: &str = "/ui/vault";

/// JSON API base path for the Vault.
pub const VAULT_API_PATH: &str = "/api/vault";

/// Format a Unix epoch milliseconds timestamp as `"YYYY-MM-DD · HH:MM UTC"`.
pub fn format_vault_timestamp_ms(ms: i64) -> String {
    format_routine_timestamp_ms(ms)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultSecretItemView {
    pub id: String,
    pub scope: String,
    pub scope_label: String,
    pub scope_hue: Option<Hue>,
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub updated_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultConsoleModel {
    /// Selected agent scope (`"agent:<id>"`).
    pub filter_scope: String,
    pub secrets: Vec<VaultSecretItemView>,
    pub notice: Option<String>,
}

impl VaultConsoleModel {
    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let selected_agent_id = bootstrap.resolve_console_agent_id(None);
        let filter_scope = if selected_agent_id.is_empty() {
            String::new()
        } else {
            format!("agent:{selected_agent_id}")
        };
        Self {
            filter_scope,
            ..Self::default()
        }
    }
}

pub fn vault_secret_item_api_path(secret_id: &str) -> String {
    format!("{VAULT_API_PATH}/{}", query_escape(secret_id))
}

pub fn vault_request_submit_api_path(request_id: &str) -> String {
    format!(
        "{VAULT_API_PATH}/requests/{}/submit",
        query_escape(request_id)
    )
}

pub fn vault_request_decline_api_path(request_id: &str) -> String {
    format!(
        "{VAULT_API_PATH}/requests/{}/decline",
        query_escape(request_id)
    )
}

fn render_secret_row(item: &VaultSecretItemView, is_template: bool) -> impl IntoView + use<> {
    let scope_style = item
        .scope_hue
        .map(|h| format!("--sigil-hue:{};", h.get()))
        .unwrap_or_default();
    let env_var_display = format!("${}", item.name);
    let description = item.description.clone().unwrap_or_default();
    let has_description = !description.is_empty();

    view! {
        <li
            class="routines__row vault__row"
            data-vault-row
            data-secret-id=item.id.clone()
            data-secret-scope=item.scope.clone()
            data-secret-name=item.name.clone()
            style=scope_style
            hidden=is_template
        >
            <button
                type="button"
                class="routines__entry vault__entry"
                data-vault-select=item.id.clone()
                data-secret-scope=item.scope.clone()
                data-secret-name=item.name.clone()
                data-secret-description=item.description.clone().unwrap_or_default()
            >
                <span
                    class="routines__status-dot vault__status-dot"
                    aria-hidden="true"
                ></span>
                <span class="routines__entry-main">
                    <span class="routines__entry-top">
                        <code class="routines__skill-badge vault__env-badge">{env_var_display}</code>
                    </span>
                    {has_description.then(|| view! {
                        <span class="routines__entry-meta">
                            <span>{description.clone()}</span>
                        </span>
                    })}
                </span>
            </button>
            <div class="routines__row-actions">
                <button
                    type="button"
                    class="routines__icon-btn routines__icon-btn--danger"
                    data-vault-delete-ask
                    title="Delete secret"
                    aria-label=format!("Delete {}", item.name)
                >
                    "×"
                </button>
                <span class="routines__delete-confirm" data-vault-delete-confirm hidden>
                    <button
                        type="button"
                        class="routines__confirm-yes"
                        data-vault-delete-yes=item.id.clone()
                    >
                        {inscription("Delete".to_string())}
                    </button>
                    <button
                        type="button"
                        class="routines__confirm-keep"
                        data-vault-delete-keep
                    >
                        {inscription("Keep".to_string())}
                    </button>
                </span>
            </div>
        </li>
    }
}

/// `.vault__console`: rendered both inside `<dialog data-vault-dialog>` on initial SSR and
/// returned by `GET /ui/vault`.
pub fn vault_console(
    bootstrap: &ShellBootstrap,
    model: &VaultConsoleModel,
) -> impl IntoView + use<> {
    let requested_agent_id = model
        .filter_scope
        .strip_prefix("agent:")
        .unwrap_or(model.filter_scope.as_str())
        .trim();
    let active_agent = bootstrap.resolve_active_agent(requested_agent_id);
    let active_filter = active_agent
        .map(|a| format!("agent:{}", a.id))
        .unwrap_or_else(|| model.filter_scope.clone());

    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();

    let agent_pills = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let filter_val = format!("agent:{}", agent.id);
            let chosen = active_filter == filter_val;
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if chosen { "true" } else { "false" }
                    class="routines__filter-pill"
                    data-vault-filter=filter_val
                    data-vault-agent=agent.id.clone()
                    data-chosen=chosen.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="routines__target-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let (boot_state, boot_hue) = bootstrap.vault_tool_activity();
    let meridian_state = boot_state.unwrap_or("");
    let meridian_hue = boot_hue
        .or_else(|| bootstrap.vault_hue.map(|h| h.get()))
        .map(|h| h.to_string())
        .unwrap_or_default();

    let list_empty = model.secrets.is_empty();
    let rows = model
        .secrets
        .iter()
        .map(|item| render_secret_row(item, false))
        .collect_view();

    let template_item = VaultSecretItemView {
        id: "vs_template".to_string(),
        scope: active_filter.clone(),
        scope_label: active_agent.map(|a| a.name.clone()).unwrap_or_default(),
        scope_hue: active_agent.map(|a| a.persona.hue()),
        name: "TEMPLATE_KEY".to_string(),
        label: "Template Key".to_string(),
        description: Some("Template".to_string()),
        updated_label: "—".to_string(),
    };
    let template_row = render_secret_row(&template_item, true);

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    view! {
        <div
            class="genesis__console routines__console vault__console"
            data-vault-console
            data-vault-filter=active_filter
            data-vault-api-path=VAULT_API_PATH
            data-vault-meridian-state=(!meridian_state.is_empty()).then_some(meridian_state)
            data-vault-meridian-hue=(!meridian_hue.is_empty()).then_some(meridian_hue)
            style=console_style
        >
            <header class="genesis__header routines__header vault__header">
                <div class="routines__title-group">
                    <span class="genesis__eyebrow">"Vault"</span>
                    <div class="routines__filters" role="tablist" aria-label="Agent vault">
                        {agent_pills}
                    </div>
                </div>
                <div class="routines__header-actions">
                    <button
                        type="button"
                        class="routines__action console-fs-btn"
                        data-vault-fullscreen-toggle
                        aria-pressed="false"
                        title="Toggle fullscreen vault"
                        aria-label="Toggle fullscreen vault"
                    >
                        <span class="console-fs-expand">{inscription("⤢ Expand".to_string())}</span>
                        <span class="console-fs-restore">{inscription("⤡ Restore".to_string())}</span>
                    </button>
                    <button
                        type="button"
                        class="genesis__close routines__close"
                        data-vault-close
                        aria-label="Close vault"
                    >
                        "×"
                    </button>
                </div>
            </header>

            <p
                class="routines__notice vault__notice"
                role="alert"
                data-vault-notice
                hidden=!has_notice
            >
                {notice_text}
            </p>

            <div class="routines__panes vault__panes">
                <section
                    class="routines__list-pane vault__list-pane"
                    data-vault-list-pane
                    aria-label="Stored secrets"
                >
                    <ul class="routines__list vault__list" role="list">
                        {rows}
                        {template_row}
                    </ul>
                    {list_empty.then(|| view! {
                        <p class="routines__empty">
                            "No secrets"
                        </p>
                    })}
                </section>

                <section
                    class="routines__detail-pane vault__detail-pane"
                    data-vault-detail-pane
                    aria-label="Secret"
                >
                    <form
                        class="routines__form vault__form"
                        data-vault-form
                        autocomplete="off"
                        data-1p-ignore="true"
                        data-lpignore="true"
                        data-bwignore="true"
                        data-form-type="other"
                    >
                        <input type="hidden" value="" data-vault-form-id/>
                        <header class="genesis__pane-head vault__form-head">
                            <span class="genesis__pane-title" data-vault-form-heading>
                                "Secret"
                            </span>
                        </header>

                        <div class="routines__form-body">
                            <label class="routines__field">
                                <span class="routines__field-label">"Variable"</span>
                                <input
                                    type="text"
                                    class="routines__input"
                                    data-vault-input-name
                                    placeholder="API_KEY"
                                    maxlength="64"
                                    required
                                    autocomplete="off"
                                    autocorrect="off"
                                    autocapitalize="off"
                                    spellcheck="false"
                                    data-1p-ignore="true"
                                    data-lpignore="true"
                                    data-bwignore="true"
                                    data-form-type="other"
                                />
                            </label>

                            <label class="routines__field">
                                <span class="routines__field-label">"Value"</span>
                                <div class="vault__secret-input-row">
                                    <input
                                        type="text"
                                        class="routines__input vault__secret-input"
                                        data-vault-input-value
                                        data-vault-masked="true"
                                        placeholder="Secret value"
                                        required
                                        autocomplete="off"
                                        autocorrect="off"
                                        autocapitalize="off"
                                        spellcheck="false"
                                        data-1p-ignore="true"
                                        data-lpignore="true"
                                        data-bwignore="true"
                                        data-form-type="other"
                                    />
                                    <button
                                        type="button"
                                        class="routines__action vault__reveal-btn"
                                        data-vault-toggle-visibility
                                        aria-label="Reveal or hide secret value"
                                    >
                                        {inscription("Show".to_string())}
                                    </button>
                                </div>
                            </label>

                            <label class="routines__field">
                                <span class="routines__field-label">"Description"</span>
                                <textarea
                                    rows="2"
                                    class="routines__textarea vault__description-input"
                                    data-vault-input-description
                                    placeholder="Optional note"
                                    maxlength="280"
                                    autocomplete="off"
                                    autocorrect="off"
                                    autocapitalize="off"
                                    data-1p-ignore="true"
                                    data-lpignore="true"
                                    data-bwignore="true"
                                    data-form-type="other"
                                ></textarea>
                            </label>
                        </div>

                        <footer class="routines__form-footer">
                            <button type="submit" class="routines__action routines__action--primary">
                                {inscription("Save".to_string())}
                            </button>
                            <button
                                type="button"
                                class="routines__action"
                                data-vault-form-reset
                            >
                                {inscription("Clear".to_string())}
                            </button>
                        </footer>
                    </form>
                </section>
            </div>
        </div>
    }
}

/// Render an inline secret request card inside the conversation stream (`section.stream`).
pub fn vault_request_card(
    bootstrap: &ShellBootstrap,
    req: &VaultSecretRequestView,
    is_template: bool,
) -> impl IntoView + use<> {
    let agent_name = bootstrap.display_name(&req.agent_id);
    let style = bootstrap
        .agent(&req.agent_id)
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();
    let prompt_text = req.prompt.clone().unwrap_or_else(|| {
        format!(
            "{agent_name} requested the following secret(s) to continue. Values are encrypted directly in the Vault and never sent to the LLM."
        )
    });
    let submit_path = vault_request_submit_api_path(&req.id);
    let decline_path = vault_request_decline_api_path(&req.id);

    let items_view = req
        .items
        .iter()
        .map(|item: &VaultRequestItemView| {
            let env_badge = format!("${}", item.name);
            let desc = item.description.clone().unwrap_or_default();
            let has_desc = !desc.is_empty();
            view! {
                <div
                    class="vault-card__item"
                    data-vault-request-item
                    data-vault-item-name=item.name.clone()
                >
                    <div class="vault-card__item-head">
                        <span class="vault-card__item-label">{item.label.clone()}</span>
                        <code class="routines__skill-badge vault__env-badge">{env_badge}</code>
                    </div>
                    {has_desc.then(|| view! {
                        <p class="vault-card__item-desc">{desc}</p>
                    })}
                    <div class="vault__secret-input-row">
                        <input
                            type="text"
                            class="routines__input vault-card__input"
                            data-vault-request-input=item.name.clone()
                            data-vault-masked="true"
                            placeholder=format!("Enter {}…", item.name)
                            required={!is_template && item.required}
                            autocomplete="off"
                            autocapitalize="off"
                            spellcheck="false"
                            data-1p-ignore="true"
                            data-lpignore="true"
                            data-bwignore="true"
                            data-form-type="other"
                        />
                        <button
                            type="button"
                            class="routines__action vault__reveal-btn"
                            data-vault-toggle-visibility
                            aria-label=format!("Show or hide {}", item.name)
                        >
                            {inscription("Show".to_string())}
                        </button>
                    </div>
                </div>
            }
        })
        .collect_view();

    let plain_speaker = agent_name.clone();
    view! {
        <article
            class="utterance utterance--agent vault-card"
            data-vault-request-card
            data-vault-request-id=req.id.clone()
            data-vault-request-agent=req.agent_id.clone()
            style=style
            hidden=is_template
        >
            <header class="vault-card__header">
                <h3 class="utterance__speaker inscription" data-inscription=agent_name>
                    <span class="inscription__plain">{plain_speaker}</span>
                </h3>
                <span class="vault-card__badge">
                    <span class="meridian__glyph-slot" inner_html=VAULT_GLYPH></span>
                    "Zero-Knowledge Secret Request"
                </span>
            </header>
            <p class="vault-card__prompt">{prompt_text}</p>
            <form
                class="vault-card__form"
                data-vault-request-form
                data-vault-submit-path=submit_path
                data-vault-decline-path=decline_path
                autocomplete="off"
                data-1p-ignore="true"
                data-lpignore="true"
                data-bwignore="true"
                data-form-type="other"
            >
                <div class="vault-card__items">
                    {items_view}
                </div>
                <div class="vault-card__controls">
                    <div class="vault-card__actions">
                        <button
                            type="submit"
                            class="routines__action routines__action--primary vault-card__submit"
                            data-vault-request-submit
                        >
                            {inscription("Store & continue".to_string())}
                        </button>
                        <button
                            type="button"
                            class="routines__action vault-card__decline"
                            data-vault-request-decline
                        >
                            {inscription("Decline".to_string())}
                        </button>
                    </div>
                </div>
                <p class="routines__notice vault-card__error" role="alert" data-vault-request-error hidden>
                    "Please enter a non-empty value for every requested secret."
                </p>
            </form>
        </article>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn vault_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = VaultConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog routines__dialog vault__dialog"
            data-vault-dialog
            data-vault-fullscreen="false"
            data-vault-ui-path=UI_VAULT_PATH
            aria-label="Vault console"
        >
            {vault_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/vault`.
pub fn vault_console_html(bootstrap: &ShellBootstrap, model: &VaultConsoleModel) -> String {
    ssr_render_to_html(|| vault_console(bootstrap, model))
}
