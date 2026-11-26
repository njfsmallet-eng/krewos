//! The cosmos shell: every server fact as plain HTML, before any script runs.
//!
//! Each region is a pure function of a [`ShellBootstrap`], used both by the full page and by the
//! `/ui/*` fragments, so a fragment is byte-identical to the matching region of `GET /`.
//!
//! ```mermaid
//! flowchart LR
//!     B[ShellBootstrap] --> C[circles nav]
//!     B --> F[field: circle threads + constellation]
//!     B --> S[stream: transcript + whisper murmurs + drafts]
//!     B --> O[souffle composer]
//!     B --> G[genesis]
//! ```

mod dialogs;
mod stream;
mod timeline;

use krewos_events::Presence;
use leptos::prelude::*;

use crate::bootstrap::{CosmosView, ShellBootstrap, agent_href};
use crate::constellation::{
    FIELD_ELEVATION, FieldLayout, FieldProjection, Point, RingOrbit, field_layout, field_positions,
    row_positions, silhouette,
};
use crate::meridian::inscription;
use crate::orrery::THREE_MODULE_PATH;
use crate::persona::Persona;
use crate::presence::presence_label;
use crate::sigil::{CrewRank, sigil_body, sigil_style_vars};
use crate::ssr_render::ssr_render_to_html;

pub use crate::browser::UI_BROWSER_PATH;
pub use crate::diff::UI_DIFF_PATH;
pub use crate::permissions::UI_PERMISSIONS_PATH;
pub use crate::routines::UI_ROUTINES_PATH;
pub use crate::terminal::UI_TERMINAL_PATH;
pub use crate::vault::UI_VAULT_PATH;
pub use crate::workspace::UI_WORKSPACE_PATH;
pub use dialogs::{GENESIS_PREVIEW_SEED, GenesisTrait, circles_nav, genesis};
pub use stream::{USER_LINE_NOT_DELIVERED, USER_SPEAKER_LABEL, souffle, stream, working_plan_dock};
pub use timeline::StoreInstant;

use stream::lightbox;

/// No-JS form targets (post / redirect / get).
pub const UI_TURNS_PATH: &str = "/ui/turns";
pub const UI_TURNS_RETRY_PATH: &str = "/ui/turns/retry";
pub const UI_TURNS_STOP_PATH: &str = "/ui/turns/stop";
pub const UI_AGENTS_PATH: &str = "/ui/agents";
pub const UI_CIRCLES_PATH: &str = "/ui/circles";
/// Fragment routes the script swaps in after server events.
pub const UI_CONSTELLATION_PATH: &str = "/ui/constellation";
pub const UI_STREAM_PATH: &str = "/ui/stream";
pub const UI_PLAN_PATH: &str = "/ui/plan";
/// The whole `main.cosmos` for a view (navigation without a reload).
pub const UI_COSMOS_PATH: &str = "/ui/cosmos";
pub const RUNTIME_EVENTS_PATH: &str = "/api/events";

/// Where one star anchor sits in the rendered view.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub agent_id: String,
    pub point: Point,
    pub drift_phase: f64,
    /// The ring the star rides in the field view; `None` everywhere else, and for the sun.
    pub orbit: Option<RingOrbit>,
    /// Part of the view's focus (circle member, intimate agent, or any agent on the field).
    pub in_view: bool,
}

/// Server-side layout of every agent for the bootstrap's view.
pub fn placements(bootstrap: &ShellBootstrap) -> Vec<Placement> {
    let focus: Vec<String> = match &bootstrap.view {
        CosmosView::Field => Vec::new(),
        CosmosView::Intimate(agent_id) => bootstrap
            .agent(agent_id)
            .map(|agent| vec![agent.id.clone()])
            .unwrap_or_default(),
        CosmosView::Circle(thread_id) => bootstrap
            .circle(thread_id)
            .map(|circle| {
                circle
                    .member_ids
                    .iter()
                    .filter(|id| bootstrap.agent(id).is_some())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    };
    let intimate = matches!(bootstrap.view, CosmosView::Intimate(_)) && focus.len() == 1;
    let circle = matches!(bootstrap.view, CosmosView::Circle(_));
    let focus_points = if intimate {
        vec![Point { x: 50.0, y: 50.0 }]
    } else {
        row_positions(focus.len())
    };
    let others: Vec<String> = bootstrap
        .agents
        .iter()
        .map(|agent| agent.id.clone())
        .filter(|id| !focus.contains(id))
        .collect();
    let field = field_positions(&others);
    let phase = |id: &str| {
        field_positions(&[id.to_string()])
            .first()
            .map_or(0.0, |slot| slot.drift_phase)
    };

    let mut out: Vec<Placement> = focus
        .iter()
        .zip(focus_points)
        .map(|(id, point)| Placement {
            agent_id: id.clone(),
            point,
            drift_phase: phase(id),
            orbit: None,
            in_view: true,
        })
        .collect();
    // DM and circle views show only conversation participants, not the dimmed field roster.
    if !intimate && !circle {
        let field_in_view = focus.is_empty();
        out.extend(field.into_iter().map(|slot| Placement {
            agent_id: slot.agent_id,
            point: slot.point,
            drift_phase: slot.drift_phase,
            orbit: slot.orbit,
            in_view: field_in_view,
        }));
    }
    // Keep roster order in the markup so focus order matches the store.
    out.sort_by_key(|placement| {
        bootstrap
            .agents
            .iter()
            .position(|agent| agent.id == placement.agent_id)
    });
    out
}

/// The free field's orrery for the whole roster.
fn roster_layout(bootstrap: &ShellBootstrap) -> FieldLayout {
    let ids: Vec<String> = bootstrap
        .agents
        .iter()
        .map(|agent| agent.id.clone())
        .collect();
    field_layout(&ids)
}

fn star_style(placement: &Placement, persona: &Persona) -> String {
    format!(
        "--x:{:.2};--y:{:.2};--drift:{:.3};{};",
        placement.point.x,
        placement.point.y,
        placement.drift_phase,
        sigil_style_vars(persona)
    )
}

/// A field star's orbital parameters and initial reference size (`--ring-*`, `--body-d`,
/// `--body-px`, `--orbit-depth`) consumed by the 3D WebGL projector.
fn field_body_style(
    placement: &Placement,
    roster_index: usize,
    projection: FieldProjection,
) -> String {
    let look = silhouette(roster_index);
    let body_px = projection.body_px(look.diameter);
    let depth = placement
        .orbit
        .map_or(0.5, |orbit| projection.project(orbit.world_at(0.0)).depth);
    let ring = placement
        .orbit
        .map(|orbit| {
            format!(
                "--ring-r:{:.4};--ring-phase:{:.4};--ring-period:{:.2};",
                orbit.radius, orbit.phase.0, orbit.period
            )
        })
        .unwrap_or_default();
    format!(
        "{ring}--body-d:{:.4};--body-px:{body_px:.2}px;--orbit-depth:{depth:.4};",
        look.diameter
    )
}

/// `ul[data-constellation]`: one star anchor per agent with transparent hitbox and Sora labels
/// projected over the 3D WebGL celestial bodies.
pub fn constellation(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let projection = roster_layout(bootstrap).projection;
    let stars = placements(bootstrap)
        .into_iter()
        .filter_map(|placement| {
            let agent = bootstrap.agent(&placement.agent_id)?.clone();
            let presence = bootstrap.presence_of(&agent.id);
            let roster_index = bootstrap
                .agents
                .iter()
                .position(|known| known.id == agent.id)
                .unwrap_or(0);
            let field_look = matches!(bootstrap.view, CosmosView::Field);
            let rank = bootstrap.rank_of(&agent.id);
            let is_ringed = field_look
                && sigil_body(&agent.persona, rank) == crate::sigil::CelestialBody::Ringed;
            let style = if field_look {
                format!(
                    "{}{}",
                    star_style(&placement, &agent.persona),
                    field_body_style(&placement, roster_index, projection)
                )
            } else {
                star_style(&placement, &agent.persona)
            };
            let current = bootstrap.view == CosmosView::Intimate(agent.id.clone());
            Some(view! {
                <li
                    data-agent-id=agent.id.clone()
                    data-agent-state=presence.presence.as_str()
                    data-in-view=if placement.in_view { "true" } else { "false" }
                    data-orbit=placement.orbit.is_some().then_some("")
                    data-ring=placement.orbit.map(|orbit| orbit.ring.to_string())
                    data-rings=is_ringed.then_some("")
                    data-sun=(rank == CrewRank::Sun).then_some("")
                    class="star"
                    style=style
                >
                    <a
                        class="sigil"
                        href=agent_href(&agent.id)
                        aria-current=current.then_some("page")
                    >
                        <span class="sigil__art" aria-hidden="true"></span>
                        <span
                            class="sigil__name inscription"
                            data-agent-name
                            data-inscription=agent.name.clone()
                        >
                            <span class="inscription__plain">{agent.name.clone()}</span>
                        </span>
                    </a>
                    <p class="sigil__title" data-agent-title>
                        {(!agent.title.is_empty()).then(|| inscription(agent.title.clone()))}
                    </p>
                    {current
                        .then(|| {
                            view! {
                                <button
                                    type="button"
                                    class="star__edit"
                                    data-agent-edit
                                    aria-label=format!("Edit {}", agent.name)
                                >
                                    "✎"
                                </button>
                            }
                        })}
                </li>
            })
        })
        .collect_view();
    view! {
        <ul class="constellation" data-constellation role="list" aria-label="Agents">
            {stars}
        </ul>
    }
}

/// Complete 3D scene manifest for Three.js (`data-orrery-scene`): every roster agent, its 3D body
/// traits and orbit, every circle, and active whispers so the 3D universe stays complete across
/// all views (`field`, `intimate`, `circle`).
fn orrery_scene_json(bootstrap: &ShellBootstrap, orrery: &FieldLayout) -> String {
    let rings: Vec<serde_json::Value> = orrery
        .rings
        .iter()
        .map(|ring| {
            serde_json::json!({
                "index": ring.index,
                "radius": ring.radius,
                "period": ring.period,
                "bodies": ring.bodies,
                "offset": ring.offset.0,
            })
        })
        .collect();
    let agents: Vec<serde_json::Value> = bootstrap
        .agents
        .iter()
        .enumerate()
        .zip(orrery.slots.iter())
        .map(|((roster_index, agent), slot)| {
            let rank = CrewRank::of_roster_index(roster_index);
            let look = silhouette(roster_index);
            let body = sigil_body(&agent.persona, rank);
            let presence = bootstrap.presence_of(&agent.id);
            serde_json::json!({
                "id": agent.id,
                "name": agent.name,
                "title": agent.title,
                "href": agent_href(&agent.id),
                "rank": rank.name(),
                "body": body.name(),
                "seed": agent.persona.seed(),
                "hue": agent.persona.hue().get(),
                "energy": agent.persona.energy().unit(),
                "warmth": agent.persona.warmth().unit(),
                "rigor": agent.persona.rigor().unit(),
                "state": presence.presence.as_str(),
                "diameter": look.diameter,
                "hoop": body == crate::sigil::CelestialBody::Ringed,
                "drift": slot.drift_phase,
                "orbit": slot.orbit.map(|orbit| serde_json::json!({
                    "ring": orbit.ring,
                    "radius": orbit.radius,
                    "phase": orbit.phase.0,
                    "period": orbit.period,
                    "omega": std::f64::consts::TAU / orbit.period,
                })),
            })
        })
        .collect();
    let circles: Vec<serde_json::Value> = bootstrap
        .circles
        .iter()
        .filter_map(|circle| {
            let members: Vec<&str> = circle
                .member_ids
                .iter()
                .filter(|id| bootstrap.agent(id).is_some())
                .map(String::as_str)
                .collect();
            (members.len() >= 2).then(|| {
                serde_json::json!({
                    "id": circle.id,
                    "members": members,
                })
            })
        })
        .collect();
    let whispers: Vec<serde_json::Value> = bootstrap
        .whispers
        .iter()
        .map(|whisper| {
            let from_hue = bootstrap
                .agent(&whisper.from_agent_id)
                .map_or(200, |agent| agent.persona.hue().get());
            let to_hue = bootstrap
                .agent(&whisper.to_agent_id)
                .map_or(200, |agent| agent.persona.hue().get());
            serde_json::json!({
                "id": whisper.id,
                "from": whisper.from_agent_id,
                "to": whisper.to_agent_id,
                "from_hue": from_hue,
                "to_hue": to_hue,
            })
        })
        .collect();
    serde_json::json!({
        "rings": rings,
        "agents": agents,
        "circles": circles,
        "whispers": whispers,
    })
    .to_string()
}

/// `section[data-field]`: WebGL2 3D cosmos stage and projected HTML star anchors across every
/// view (`field`, `intimate`, `circle`).
pub fn field(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let orrery = roster_layout(bootstrap);
    let view = orrery.projection;
    let scene = orrery_scene_json(bootstrap, &orrery);
    view! {
        <section
            class="field"
            data-field
            aria-label="Constellation"
            data-three-module=THREE_MODULE_PATH
            data-orrery-elevation=format!("{:.2}", FIELD_ELEVATION.0)
            data-orrery-extent=format!("{:.4}", view.extent)
            data-orrery-scene=scene
        >
            {constellation(bootstrap)}
        </section>
    }
}

/// `{"<presence>": "<label>"}` for every presence: the script reads labels, never spells states.
pub fn presence_labels_json() -> String {
    let labels: serde_json::Map<String, serde_json::Value> = Presence::ALL
        .into_iter()
        .map(|p| (p.as_str().to_string(), presence_label(p).into()))
        .collect();
    serde_json::Value::Object(labels).to_string()
}

/// The whole cosmos for one view.
pub fn cosmos(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let notice = bootstrap.notice.map(|notice| {
        view! {
            <p class="notice" role="alert" data-ui-notice=notice.code()>
                {notice.message()}
            </p>
        }
    });
    let view_id = match &bootstrap.view {
        CosmosView::Field => String::new(),
        CosmosView::Intimate(id) | CosmosView::Circle(id) => id.clone(),
    };
    let crew_empty = bootstrap.agents.is_empty();
    view! {
        <main
            class="cosmos"
            data-cosmos
            data-crew-empty=if crew_empty { "true" } else { "false" }
            data-view=bootstrap.view.kind()
            data-view-id=view_id
            data-runtime-events-sse=RUNTIME_EVENTS_PATH
            data-event-cursor=bootstrap.event_cursor.to_string()
            data-view-href=bootstrap.view.href()
            data-presence-labels=presence_labels_json()
            data-ui-cosmos-path=UI_COSMOS_PATH
            data-ui-stream-path=UI_STREAM_PATH
            data-ui-plan-path=UI_PLAN_PATH
        >
            {notice}
            {circles_nav(bootstrap)}
            {field(bootstrap)}
            {stream(bootstrap)}
            {souffle(bootstrap)}
            {lightbox(bootstrap)}
            {genesis(bootstrap)}
            {crate::workspace::workspace_dialog(bootstrap)}
            {crate::terminal::terminal_dialog(bootstrap)}
            {crate::browser::browser_dialog(bootstrap)}
            {crate::routines::routines_dialog(bootstrap)}
            {crate::vault::vault_dialog(bootstrap)}
            {crate::permissions::permissions_dialog(bootstrap)}
            {crate::diff::diff_dialog(bootstrap)}
            <p class="sr-only" data-presence-announcer aria-live="polite"></p>
        </main>
    }
}

/// Fragment: `section[data-field]` (constellation).
pub fn field_html(bootstrap: &ShellBootstrap) -> String {
    ssr_render_to_html(|| field(bootstrap))
}

/// Fragment: `section.stream`.
pub fn stream_html(bootstrap: &ShellBootstrap) -> String {
    ssr_render_to_html(|| stream(bootstrap))
}

/// Fragment: `div[data-working-plan-dock]`.
pub fn plan_dock_html(bootstrap: &ShellBootstrap) -> String {
    ssr_render_to_html(|| working_plan_dock(bootstrap))
}

/// Full cosmos markup (SSR tests).
pub fn cosmos_html(bootstrap: &ShellBootstrap) -> String {
    ssr_render_to_html(|| cosmos(bootstrap))
}
