//! Stream transcript (`section.stream`), utterances, whisper murmurs, souffle composer (`form.souffle`),
//! and attachment lightbox (`dialog[data-lightbox]`).

use leptos::prelude::*;

use crate::bootstrap::{
    CosmosView, LivePhase, LiveTurnView, MessageAttachmentView, ShellBootstrap, TranscriptRole,
    TranscriptRow, UiNotice, WhisperView, WorkingPlanView, query_escape,
    upstream_turn_failure_code,
};
use crate::composer::{
    COMPOSER_SENDING_STATUS, COMPOSER_UPLOADING_STATUS, GET_SKILLS_API_PATH,
    IMAGE_ATTACHMENT_ALT_LABEL, IMAGE_ATTACHMENT_BUSY_NOTICE, IMAGE_ATTACHMENT_COMMAND_NOTICE,
    IMAGE_ATTACHMENT_MAX_BYTES, IMAGE_ATTACHMENT_MAX_COUNT, IMAGE_ATTACHMENT_MAX_TOTAL_BYTES,
    IMAGE_ATTACHMENT_REMOVE_LABEL, IMAGE_ATTACHMENT_TOO_HEAVY_NOTICE,
    IMAGE_ATTACHMENT_TOO_LARGE_NOTICE, IMAGE_ATTACHMENT_TOO_MANY_NOTICE,
    IMAGE_ATTACHMENT_UNKNOWN_NOTICE, IMAGE_ATTACHMENT_UNREADABLE_NOTICE,
    IMAGE_ATTACHMENT_UNSUPPORTED_NOTICE, IMAGE_ATTACHMENT_UPLOAD_FAILED_NOTICE,
    POST_ATTACHMENTS_API_PATH, POST_TURNS_API_PATH, POST_TURNS_STOP_API_PATH, SKILL_COMMAND_PREFIX,
};
use crate::markdown::render_markdown;
use crate::meridian::{
    COPY_GLYPH, DESCENT_GLYPH, FRAME_GLYPH, STAIRCASE_GLYPH, STOP_GLYPH, WHISPER_GLYPH, inscription,
};
use crate::sigil::sigil_style_vars;

use super::timeline::{StoreInstant, StreamItem, interleave};
use super::{UI_TURNS_PATH, UI_TURNS_RETRY_PATH, UI_TURNS_STOP_PATH};

/// Label of a user line the server never delivered (also handed to the script by the stream).
pub const USER_LINE_NOT_DELIVERED: &str = "Not delivered";

/// Hidden speaker heading of the user's own lines (also handed to the script by the stream).
pub const USER_SPEAKER_LABEL: &str = "You";

fn whisper_time(created_at: &str) -> Option<impl IntoView + use<>> {
    StoreInstant::parse(created_at)
        .map(|instant| view! { " " <time datetime=instant.iso()>{instant.clock()}</time> })
}

/// `--from-hue`/`--to-hue` of a whisper's two agents; an unknown agent keeps the CSS fallback.
fn whisper_hues(bootstrap: &ShellBootstrap, whisper: &WhisperView) -> String {
    let hue = |id: &str| bootstrap.agent(id).map(|agent| agent.persona.hue().get());
    [
        ("--from-hue", hue(&whisper.from_agent_id)),
        ("--to-hue", hue(&whisper.to_agent_id)),
    ]
    .into_iter()
    .filter_map(|(var, hue)| hue.map(|hue| format!("{var}:{hue}")))
    .collect::<Vec<_>>()
    .join(";")
}

/// Whether a whisper note repeats its own head (names, time) or leaves it to the murmur summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteHead {
    /// One of several whispers: each names its own sender and recipient.
    Shown,
    /// A lone whisper: the murmur summary already names both agents and the time.
    InSummary,
}

/// `article.whisper-note`: the head (arc glyph, sender → recipient, time) when shown, then the words.
fn whisper_note(
    bootstrap: &ShellBootstrap,
    whisper: &WhisperView,
    head: NoteHead,
) -> impl IntoView + use<> {
    let head = match head {
        NoteHead::Shown => Some(view! {
            <p class="whisper-note__head">
                <span class="meridian__glyph-slot" inner_html=WHISPER_GLYPH></span>
                <span class="whisper-note__names">
                    {inscription(bootstrap.display_name(&whisper.from_agent_id))}
                    <span class="whisper-note__arrow">" → "</span>
                    {inscription(bootstrap.display_name(&whisper.to_agent_id))}
                </span>
                {whisper_time(&whisper.created_at)}
            </p>
        }),
        NoteHead::InSummary => None,
    };
    view! {
        <li>
            <article
                data-whisper-id=whisper.id.clone()
                data-from=whisper.from_agent_id.clone()
                data-to=whisper.to_agent_id.clone()
                class="whisper-note"
                style=whisper_hues(bootstrap, whisper)
            >
                {head}
                <p class="whisper-note__body">{whisper.body.clone()}</p>
            </article>
        </li>
    }
}

/// Participants of a run of whispers, in order of first appearance.
fn murmur_participants<'a>(whispers: &[&'a WhisperView]) -> Vec<&'a str> {
    let mut participants: Vec<&str> = Vec::new();
    for whisper in whispers {
        for id in [whisper.from_agent_id.as_str(), whisper.to_agent_id.as_str()] {
            if !participants.contains(&id) {
                participants.push(id);
            }
        }
    }
    participants
}

/// `details.murmur`: a run of whispers folded on the thread of light. Folded, one hue bead per
/// participant and the count; opened, every whisper in time order. Readable without script.
fn murmur(bootstrap: &ShellBootstrap, whispers: &[&WhisperView]) -> impl IntoView + use<> {
    let (Some(first), Some(last)) = (whispers.first(), whispers.last()) else {
        return ().into_any();
    };
    let beads = murmur_participants(whispers)
        .into_iter()
        .filter_map(|id| bootstrap.agent(id))
        .map(|agent| {
            view! { <span class="murmur__bead" style=format!("--hue:{}", agent.persona.hue().get())></span> }
        })
        .collect_view();
    let label = match whispers {
        [only] => view! {
            <span class="murmur__label whisper-note__names">
                {inscription(bootstrap.display_name(&only.from_agent_id))}
                <span class="whisper-note__arrow">" → "</span>
                {inscription(bootstrap.display_name(&only.to_agent_id))}
            </span>
        }
        .into_any(),
        many => view! { <span class="murmur__label">{format!("{} whispers", many.len())}</span> }
            .into_any(),
    };
    let head = match whispers {
        [_] => NoteHead::InSummary,
        _ => NoteHead::Shown,
    };
    let notes = whispers
        .iter()
        .map(|whisper| whisper_note(bootstrap, whisper, head))
        .collect_view();
    view! {
        <details
            data-murmur
            data-murmur-id=first.id.clone()
            class="murmur"
            style=whisper_hues(bootstrap, first)
        >
            <summary class="murmur__summary">
                <span class="meridian__glyph-slot" inner_html=WHISPER_GLYPH></span>
                <span class="murmur__beads" aria-hidden="true">{beads}</span>
                {label}
                {whisper_time(&last.created_at)}
            </summary>
            <ol class="murmur__notes" role="list">{notes}</ol>
        </details>
    }
    .into_any()
}

/// `section.stream[role=log]`: persisted transcript plus in-flight drafts and tool runs.
pub fn stream(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let older = bootstrap
        .older_cursor
        .as_deref()
        .filter(|c| !c.is_empty())
        .map(|cursor| {
            let href = bootstrap.view.before_href(cursor);
            let cursor_owned = cursor.to_string();
            view! {
                <nav class="stream__history" data-stream-history aria-label="Earlier messages">
                    <a
                        class="stream__older"
                        href=href
                        data-stream-older
                        data-before-cursor=cursor_owned
                    >
                        "Earlier messages"
                    </a>
                </nav>
            }
        });
    let rows = interleave(
        &bootstrap.transcript,
        &bootstrap.whispers,
        &bootstrap.recent_workspace_edits,
    )
    .into_iter()
    .map(|item| match item {
        StreamItem::Murmur(whispers) => murmur(bootstrap, &whispers).into_any(),
        StreamItem::Row(row) => utterance(bootstrap, row),
        StreamItem::EditPill(edit) => {
            crate::permissions::workspace_edit_pill(bootstrap, edit, false).into_any()
        }
    })
    .collect_view();
    let vault_cards = bootstrap
        .pending_secret_requests
        .iter()
        .map(|req| crate::vault::vault_request_card(bootstrap, req, false))
        .collect_view();
    let approval_cards = bootstrap
        .pending_approval_requests
        .iter()
        .map(|req| crate::permissions::permission_approval_card(bootstrap, req, false))
        .collect_view();
    let live = bootstrap
        .live
        .iter()
        .filter_map(|run| live_line(bootstrap, run))
        .collect::<Vec<_>>();
    let empty = bootstrap.transcript.is_empty()
        && bootstrap.whispers.is_empty()
        && bootstrap.pending_secret_requests.is_empty()
        && bootstrap.pending_approval_requests.is_empty()
        && bootstrap.recent_workspace_edits.is_empty()
        && live.is_empty();
    let live = live.into_iter().collect_view();
    view! {
        <section
            class="stream"
            data-stream
            data-stream-pinned
            role="log"
            aria-label="Conversation"
            aria-live="polite"
            data-stream-empty=if empty { "true" } else { "false" }
            data-stream-failed-label=USER_LINE_NOT_DELIVERED
            data-stream-image-label=IMAGE_ATTACHMENT_ALT_LABEL
            data-stream-user-label=USER_SPEAKER_LABEL
        >
            {older}
            {rows}
            {vault_cards}
            {approval_cards}
            {live}
        </section>
    }
}

/// `article[data-live-agent]`: one agent at work, from its first thought to its stored reply.
/// Words already stored in the transcript are not shown again; with nothing else left (no tool
/// in use), the stored reply has ended the line.
fn live_line(bootstrap: &ShellBootstrap, run: &LiveTurnView) -> Option<AnyView> {
    let stored = run.draft.as_ref().is_some_and(|draft| {
        bootstrap
            .transcript
            .iter()
            .any(|row| row.id == draft.message_id)
    });
    if stored && run.tool_name.is_none() {
        return None;
    }
    let run = LiveTurnView {
        draft: run.draft.clone().filter(|_| !stored),
        ..run.clone()
    };
    let phase = run.phase();
    let message_id = run.draft.as_ref().map(|draft| draft.message_id.clone());
    let words = run.draft.as_ref().map(|draft| {
        view! {
            <div
                class="utterance__text utterance__text--markdown"
                data-draft-text
                data-draft-markdown=draft.text.clone()
                inner_html=render_markdown(&draft.text)
            ></div>
        }
    });
    let tool = run.tool_name.clone().map(|name| {
        let console = ShellBootstrap::tool_console_target(&name);
        view! {
            <p class="utterance__tool">
                <code class="utterance__tool-name" data-tool-console=console>{name}</code>
            </p>
        }
    });
    let thought = (phase == LivePhase::Thinking)
        .then(|| view! { <p class="utterance__thinking" aria-hidden="true"></p> });
    Some(
        view! {
            <article
                data-live-agent=run.agent_id.clone()
                data-live-phase=phase.name()
                data-draft=message_id.is_some().then_some("")
                data-message-id=message_id
                data-assistant-agent-id=run.agent_id.clone()
                aria-busy="true"
                class="utterance utterance--agent utterance--live"
                style=speaker_style(bootstrap, &run.agent_id)
            >
                {speaker(bootstrap.display_name(&run.agent_id))}
                {words}
                {tool}
                {thought}
            </article>
        }
        .into_any(),
    )
}

fn attachment_fetch_path(id: &str) -> String {
    format!("{POST_ATTACHMENTS_API_PATH}/{}", query_escape(id))
}

/// User-message images in send order.
fn message_attachments(attachments: &[MessageAttachmentView]) -> impl IntoView + use<> {
    attachments
        .iter()
        .enumerate()
        .map(|(index, att)| {
            let n = index + 1;
            let href = attachment_fetch_path(&att.id);
            let src = href.clone();
            let alt = format!("{IMAGE_ATTACHMENT_ALT_LABEL} {n}");
            view! {
                <a
                    class="utterance__attachment-link"
                    href=href
                    target="_blank"
                    rel="noopener"
                >
                    <img
                        class="utterance__attachment-img"
                        data-attachment-id=att.id.clone()
                        src=src
                        alt=alt
                        loading="lazy"
                    />
                </a>
            }
        })
        .collect_view()
}

fn user_utterance_content(row: &TranscriptRow) -> impl IntoView + use<> {
    let has_text = !row.body.is_empty();
    let has_images = !row.attachments.is_empty();
    view! {
        {has_images.then(|| view! {
            <div
                class="utterance__attachments"
                data-attachment-count=row.attachments.len().to_string()
            >
                {message_attachments(&row.attachments)}
            </div>
        })}
        {has_text.then(|| view! {
            <p class="utterance__text">{row.body.clone()}</p>
        })}
    }
}

fn utterance_actions(
    body: &str,
    created_at: &str,
    copy_label: &'static str,
    always_copy: bool,
) -> Option<impl IntoView + use<>> {
    let has_copy = always_copy || !body.is_empty();
    let instant = StoreInstant::parse(created_at);
    if !has_copy && instant.is_none() {
        return None;
    }
    let markdown = body.to_string();
    Some(view! {
        <div class="utterance__actions">
            {has_copy.then(|| view! {
                <button
                    type="button"
                    class="utterance__copy"
                    data-utterance-copy
                    data-utterance-markdown=markdown
                    aria-label=copy_label
                >
                    <span class="meridian__glyph-slot" inner_html=COPY_GLYPH></span>
                </button>
            })}
            {instant.map(|inst| view! {
                <time class="utterance__time" datetime=inst.iso()>{inst.stamp()}</time>
            })}
        </div>
    })
}

/// `article.utterance`: one persisted canal or DM line.
fn utterance(bootstrap: &ShellBootstrap, row: &TranscriptRow) -> AnyView {
    match row.role {
        TranscriptRole::User => {
            if let Some(code) =
                upstream_turn_failure_code(row.turn_status.as_deref()).map(str::to_string)
            {
                let (retry_agent_id, retry_thread_id) = match &bootstrap.view {
                    CosmosView::Intimate(agent_id) => (agent_id.clone(), String::new()),
                    CosmosView::Circle(thread_id) => (String::new(), thread_id.clone()),
                    CosmosView::Field => (String::new(), String::new()),
                };
                let retry_api_path = format!("/api/turns/{}/retry", query_escape(&row.id));
                view! {
                    <article
                        data-chat-turn
                        data-user-message
                        data-message-id=row.id.clone()
                        data-turn-status=code
                        class="utterance utterance--user utterance--failed"
                    >
                        <h3 class="utterance__speaker sr-only">{USER_SPEAKER_LABEL}</h3>
                        <span class="utterance__failed">{USER_LINE_NOT_DELIVERED}</span>
                        {user_utterance_content(row)}
                        <form
                            method="post"
                            action=UI_TURNS_RETRY_PATH
                            data-turn-retry
                            data-retry-api-path=retry_api_path
                            class="utterance__retry-form"
                        >
                            <input type="hidden" name="turn_id" value=row.id.clone()/>
                            {(!retry_agent_id.is_empty()).then(|| view! {
                                <input type="hidden" name="agent_id" value=retry_agent_id.clone()/>
                            })}
                            {(!retry_thread_id.is_empty()).then(|| view! {
                                <input type="hidden" name="thread_id" value=retry_thread_id.clone()/>
                            })}
                            <button type="submit" class="utterance__retry">"Retry"</button>
                        </form>
                        {utterance_actions(&row.body, &row.created_at, "Copy message", false)}
                    </article>
                }
                .into_any()
            } else {
                view! {
                    <article
                        data-chat-turn
                        data-user-message
                        data-message-id=row.id.clone()
                        class="utterance utterance--user"
                    >
                        <h3 class="utterance__speaker sr-only">{USER_SPEAKER_LABEL}</h3>
                        {user_utterance_content(row)}
                        {utterance_actions(&row.body, &row.created_at, "Copy message", false)}
                    </article>
                }
                .into_any()
            }
        }
        TranscriptRole::Assistant => {
            let agent_id = row.agent_id.clone().unwrap_or_default();
            view! {
                <article
                    data-chat-turn
                    data-assistant-message
                    data-message-id=row.id.clone()
                    data-assistant-agent-id=agent_id.clone()
                    class="utterance utterance--agent"
                    style=speaker_style(bootstrap, &agent_id)
                >
                    {speaker(bootstrap.display_name(&agent_id))}
                    <div
                        class="utterance__text utterance__text--markdown"
                        inner_html=render_markdown(&row.body)
                    ></div>
                    {utterance_actions(&row.body, &row.created_at, "Copy reply", true)}
                </article>
            }
            .into_any()
        }
    }
}

/// `h3.utterance__speaker`: the speaking agent's name as an inscription.
fn speaker(name: String) -> impl IntoView {
    let plain = name.clone();
    view! {
        <h3 class="utterance__speaker inscription" data-inscription=name>
            <span class="inscription__plain">{plain}</span>
        </h3>
    }
}

fn speaker_style(bootstrap: &ShellBootstrap, agent_id: &str) -> String {
    bootstrap
        .agent(agent_id)
        .map(|agent| sigil_style_vars(&agent.persona))
        .unwrap_or_default()
}

fn plan_step_status_label(status: &str) -> &'static str {
    match status {
        "done" => "Done",
        "in_progress" => "In progress",
        "blocked" => "Blocked",
        "skipped" => "Skipped",
        _ => "Pending",
    }
}

fn plan_summary_state(plan: &WorkingPlanView) -> &'static str {
    if plan.steps.iter().any(|s| s.status == "blocked") {
        "blocked"
    } else if plan.steps.iter().any(|s| s.status == "in_progress") {
        "in_progress"
    } else if !plan.steps.is_empty()
        && plan
            .steps
            .iter()
            .all(|s| s.status == "done" || s.status == "skipped")
    {
        "done"
    } else {
        "pending"
    }
}

fn working_plan_card(
    bootstrap: &ShellBootstrap,
    plan: &WorkingPlanView,
    show_agent_name: bool,
) -> impl IntoView + use<> {
    let total = plan.steps.len();
    let done = plan
        .steps
        .iter()
        .filter(|s| s.status == "done" || s.status == "skipped")
        .count();
    let progress_pct = (done * 100).checked_div(total).unwrap_or(0);
    let state = plan_summary_state(plan);
    let active_step_title = plan
        .steps
        .iter()
        .find(|s| s.status == "in_progress")
        .map(|s| s.title.as_str());
    let headline = active_step_title
        .or_else(|| (!plan.objective.trim().is_empty()).then_some(plan.objective.as_str()))
        .unwrap_or("Working plan")
        .to_string();
    let objective = plan.objective.trim().to_string();
    let show_objective_in_body = !objective.is_empty() && objective != headline;
    let count_label = (total > 0).then(|| format!("{done}/{total}"));
    let verified_count = plan.verified_facts.len();
    let verified_badge_label = (verified_count > 0).then(|| format!("{verified_count} verified"));
    let has_meta = count_label.is_some() || verified_badge_label.is_some();
    let agent_badge = show_agent_name.then(|| bootstrap.display_name(&plan.agent_id));
    let base_style = speaker_style(bootstrap, &plan.agent_id);
    let style = if base_style.is_empty() {
        format!("--plan-progress:{progress_pct}%;")
    } else if base_style.ends_with(';') {
        format!("{base_style}--plan-progress:{progress_pct}%;")
    } else {
        format!("{base_style};--plan-progress:{progress_pct}%;")
    };
    let constraints = plan
        .constraints
        .iter()
        .filter(|c| !c.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    let has_constraints = !constraints.is_empty();
    let notes = plan.notes.trim().to_string();
    let has_notes = !notes.is_empty();
    let steps = plan
        .steps
        .iter()
        .map(|step| {
            let status = step.status.clone();
            let status_label = plan_step_status_label(&status);
            let id = step.id.clone();
            let title = step.title.clone();
            let note = step
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            view! {
                <li
                    class="working-plan__step"
                    data-plan-step-id=id
                    data-step-status=status
                >
                    <span class="working-plan__mark" aria-hidden="true"></span>
                    <span class="sr-only">{status_label}</span>
                    <span class="working-plan__step-body">
                        <span class="working-plan__step-title">{title}</span>
                        {note.map(|n| view! { <span class="working-plan__step-note">{n}</span> })}
                    </span>
                </li>
            }
        })
        .collect_view();
    let has_steps = !plan.steps.is_empty();
    let has_verified_facts = !plan.verified_facts.is_empty();
    let verified_facts_view = plan
        .verified_facts
        .iter()
        .map(|fact| {
            let key = fact.key.clone();
            let value = fact.value.clone();
            let badge = fact.badge.clone();
            let ok_attr = if fact.ok { "true" } else { "false" };
            let step_tag = fact
                .step_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("[{s}] "));
            view! {
                <li class="working-plan__fact" data-fact-ok=ok_attr>
                    <span class="working-plan__fact-kv">
                        {step_tag.map(|st| view! { <span class="working-plan__fact-step">{st}</span> })}
                        <span class="working-plan__fact-key">{key}</span>
                        <span class="working-plan__fact-eq">" = "</span>
                        <span class="working-plan__fact-val">{value}</span>
                    </span>
                    <span class="working-plan__fact-badge">{badge}</span>
                </li>
            }
        })
        .collect_view();
    let agent_id = plan.agent_id.clone();
    let updated_at = plan.updated_at.clone();

    view! {
        <details
            class="working-plan"
            data-working-plan-card
            data-plan-agent=agent_id
            data-plan-state=state
            data-plan-updated=updated_at
            style=style
        >
            <summary class="working-plan__summary">
                <span class="working-plan__beacon" aria-hidden="true"></span>
                {agent_badge.map(|name| view! {
                    <span class="working-plan__agent">{name}</span>
                })}
                <span class="working-plan__headline">{headline}</span>
                {has_meta.then(|| view! {
                    <span class="working-plan__meta">
                        {verified_badge_label.map(|vlabel| view! {
                            <span class="working-plan__facts-pill" data-plan-facts-count>{vlabel}</span>
                        })}
                        {count_label.map(|label| view! {
                            <span class="working-plan__bar" aria-hidden="true">
                                <span class="working-plan__bar-fill"></span>
                            </span>
                            <span class="working-plan__count" data-plan-count>{label}</span>
                        })}
                    </span>
                })}
                <svg
                    class="working-plan__chevron"
                    viewBox="0 0 12 12"
                    width="12"
                    height="12"
                    fill="none"
                    aria-hidden="true"
                >
                    <path
                        d="M3 4.5L6 7.5L9 4.5"
                        stroke="currentColor"
                        stroke-width="1.35"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                    />
                </svg>
            </summary>
            <div class="working-plan__body">
                {show_objective_in_body.then(|| view! {
                    <p class="working-plan__objective" data-plan-objective>{objective}</p>
                })}
                {has_constraints.then(|| {
                    let chips = constraints
                        .into_iter()
                        .map(|c| view! { <li class="working-plan__constraint">{c}</li> })
                        .collect_view();
                    view! {
                        <ul class="working-plan__constraints" role="list">{chips}</ul>
                    }
                })}
                {has_steps.then(|| view! {
                    <ol class="working-plan__steps" role="list">{steps}</ol>
                })}
                {has_verified_facts.then(|| view! {
                    <ul class="working-plan__facts" data-plan-facts role="list">{verified_facts_view}</ul>
                })}
                {has_notes.then(|| view! {
                    <p class="working-plan__notes" data-plan-notes>{notes}</p>
                })}
            </div>
        </details>
    }
}

/// `div[data-working-plan-dock]`: discreet collapsible working-plan checklist docked on the top
/// edge of the composer. Hidden (zero height) when no agent has an active plan in this thread.
pub fn working_plan_dock(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let empty = bootstrap.active_working_plans.is_empty();
    let show_agent_name =
        matches!(bootstrap.view, CosmosView::Circle(_)) || bootstrap.active_working_plans.len() > 1;
    let cards = bootstrap
        .active_working_plans
        .iter()
        .map(|plan| working_plan_card(bootstrap, plan, show_agent_name))
        .collect_view();
    view! {
        <div
            class="working-plan-dock"
            data-working-plan-dock
            role="region"
            aria-label="Working plan"
            hidden=empty
        >
            {cards}
        </div>
    }
}

/// `form.souffle`: the composer, a real form posting to [`UI_TURNS_PATH`].
pub fn souffle(bootstrap: &ShellBootstrap) -> Option<impl IntoView + use<>> {
    let (agent_id, thread_id, kind, label, souffle_style) = match &bootstrap.view {
        CosmosView::Field => return None,
        CosmosView::Intimate(agent_id) => {
            let accent_style = bootstrap.agent(agent_id).map(|agent| {
                let hue = agent.persona.hue().get();
                format!("--sigil-hue:{hue};--agent-accent:hsl({hue} 90% 62%);")
            });
            (
                agent_id.clone(),
                String::new(),
                "agent",
                format!("Message to {}", bootstrap.display_name(agent_id)),
                accent_style,
            )
        }
        CosmosView::Circle(thread_id) => (
            String::new(),
            thread_id.clone(),
            "group",
            "Message to the circle".to_string(),
            None,
        ),
    };
    let rejected_href = bootstrap.view.rejected_href(UiNotice::TurnRejected);
    let turn_in_progress_href = bootstrap.view.rejected_href(UiNotice::TurnInProgress);
    let missing_byok_href = bootstrap.view.rejected_href(UiNotice::MissingByok);
    let upstream_rejected_images_href = bootstrap
        .view
        .rejected_href(UiNotice::UpstreamRejectedImages);
    let turn_active = !bootstrap.live.is_empty();
    Some(view! {
        <form
            method="post"
            action=UI_TURNS_PATH
            data-souffle
            data-chat-composer
            data-composer-post-path=POST_TURNS_API_PATH
            data-composer-stop-path=POST_TURNS_STOP_API_PATH
            data-composer-turn-active=turn_active.then_some("")
            data-composer-attachments-path=POST_ATTACHMENTS_API_PATH
            data-composer-max-attachments=IMAGE_ATTACHMENT_MAX_COUNT.to_string()
            data-composer-max-bytes=IMAGE_ATTACHMENT_MAX_BYTES.to_string()
            data-composer-max-total-bytes=IMAGE_ATTACHMENT_MAX_TOTAL_BYTES.to_string()
            data-ui-upstream-rejected-images-href=upstream_rejected_images_href
            data-composer-agent-id=agent_id.clone()
            data-composer-thread-id=thread_id.clone()
            data-composer-thread-kind=kind
            data-ui-error-code=UiNotice::TurnRejected.code()
            data-ui-rejected-href=rejected_href
            data-ui-turn-in-progress-href=turn_in_progress_href
            data-ui-missing-byok-href=missing_byok_href
            data-composer-command-prefix=SKILL_COMMAND_PREFIX
            data-composer-skills-path=GET_SKILLS_API_PATH
            class="souffle"
            style=souffle_style
        >
            {(!agent_id.is_empty())
                .then(|| view! { <input type="hidden" name="agent_id" value=agent_id.clone()/> })}
            {(!thread_id.is_empty())
                .then(|| view! { <input type="hidden" name="thread_id" value=thread_id.clone()/> })}
            <button
                type="button"
                class="souffle__latest"
                data-stream-latest
                aria-label="Jump to latest messages"
                hidden
            >
                <span class="meridian__glyph-slot" inner_html=DESCENT_GLYPH></span>
            </button>
            {working_plan_dock(bootstrap)}
            <p
                class="souffle__attachment-notice"
                role="alert"
                data-composer-attachment-notice
                data-composer-notice-unsupported=IMAGE_ATTACHMENT_UNSUPPORTED_NOTICE
                data-composer-notice-too-large=IMAGE_ATTACHMENT_TOO_LARGE_NOTICE
                data-composer-notice-too-many=IMAGE_ATTACHMENT_TOO_MANY_NOTICE
                data-composer-notice-unknown=IMAGE_ATTACHMENT_UNKNOWN_NOTICE
                data-composer-notice-upload-failed=IMAGE_ATTACHMENT_UPLOAD_FAILED_NOTICE
                data-composer-notice-unreadable=IMAGE_ATTACHMENT_UNREADABLE_NOTICE
                data-composer-notice-busy=IMAGE_ATTACHMENT_BUSY_NOTICE
                data-composer-notice-command=IMAGE_ATTACHMENT_COMMAND_NOTICE
                data-composer-notice-too-heavy=IMAGE_ATTACHMENT_TOO_HEAVY_NOTICE
                hidden
            ></p>
            <div
                class="souffle__attachments"
                data-composer-attachments
                data-composer-image-label=IMAGE_ATTACHMENT_ALT_LABEL
                data-composer-remove-label=IMAGE_ATTACHMENT_REMOVE_LABEL
                hidden
            ></div>
            <div
                class="souffle__skills"
                data-composer-skills
                role="listbox"
                aria-label="Skills"
                hidden
            >
                {bootstrap
                    .skills
                    .iter()
                    .map(|skill| {
                        let id = skill.id.clone();
                        let slash_label = format!("/{}", skill.id);
                        let desc = skill.description.clone();
                        let desc_attr = desc.clone();
                        let members = skill.member_names.join(" · ");
                        let members_attr = members.clone();
                        let has_members = !members.is_empty();
                        view! {
                            <button
                                type="button"
                                role="option"
                                aria-selected="false"
                                class="souffle__skill"
                                data-composer-skill=id
                                data-skill-description=desc_attr
                                data-skill-members=members_attr
                            >
                                <span class="souffle__skill-head">
                                    <span class="souffle__skill-name">{slash_label}</span>
                                    {has_members.then(|| view! {
                                        <span class="souffle__skill-members">{members}</span>
                                    })}
                                </span>
                                <span class="souffle__skill-desc">{desc}</span>
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
            <div class="souffle__row">
            <button
                type="button"
                class="souffle__attach"
                data-composer-attach
                aria-label="Attach images"
                hidden
            >
                <span class="meridian__glyph-slot" inner_html=FRAME_GLYPH></span>
            </button>
            <input
                type="file"
                class="souffle__file-input sr-only"
                data-composer-file-input
                accept="image/png,image/jpeg,image/gif,image/webp"
                multiple
                tabindex="-1"
                aria-hidden="true"
            />
            <label class="souffle__label sr-only" for="souffle-message">{label}</label>
            <textarea
                id="souffle-message"
                name="message"
                rows="1"
                required
                placeholder="Breathe a message…"
                data-composer-message
                class="souffle__message"
            ></textarea>
            <button
                type="submit"
                formaction=UI_TURNS_STOP_PATH
                formnovalidate
                data-composer-stop
                class="souffle__stop"
                hidden=!turn_active
            >
                <span class="meridian__glyph-slot" inner_html=STOP_GLYPH></span>
                <span class="sr-only">"Stop"</span>
            </button>
            <button
                type="submit"
                data-composer-submit
                class="souffle__send"
                hidden=turn_active
            >
                <span class="meridian__glyph-slot" inner_html=STAIRCASE_GLYPH></span>
                <span class="sr-only">"Send"</span>
            </button>
            </div>
            <div class="souffle__chamber" aria-hidden="true">
                <span class="souffle__chamber-sheen"></span>
                <span class="souffle__chamber-edge"></span>
            </div>
            <p
                class="sr-only"
                role="status"
                data-composer-status
                data-composer-status-sending=COMPOSER_SENDING_STATUS
                data-composer-status-uploading=COMPOSER_UPLOADING_STATUS
            ></p>
        </form>
    })
}

/// `dialog[data-lightbox]`: a user line's images, one at a time. Without script each image
/// link opens the file itself; the script opens this modal and fills it.
pub(super) fn lightbox(bootstrap: &ShellBootstrap) -> Option<impl IntoView + use<>> {
    if matches!(bootstrap.view, CosmosView::Field) {
        return None;
    }
    Some(view! {
        <dialog class="lightbox" data-lightbox aria-label="Image">
            <img class="lightbox__image" data-lightbox-image alt=""/>
            <button
                type="button"
                class="lightbox__step lightbox__step--prev"
                data-lightbox-prev
                aria-label="Previous image"
            >
                "‹"
            </button>
            <button
                type="button"
                class="lightbox__step lightbox__step--next"
                data-lightbox-next
                aria-label="Next image"
            >
                "›"
            </button>
            <button
                type="button"
                class="lightbox__close"
                data-lightbox-close
                aria-label="Close"
            >
                "×"
            </button>
        </dialog>
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_fetch_path_percent_encodes_reserved_characters() {
        assert_eq!(attachment_fetch_path("att-1"), "/api/attachments/att-1");
        assert_eq!(
            attachment_fetch_path("att/1?x=2#y"),
            "/api/attachments/att%2F1%3Fx%3D2%23y"
        );
    }
}
