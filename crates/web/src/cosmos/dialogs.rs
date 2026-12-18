//! Genesis agent creation/reshape consoles (`section[data-genesis]`, `dialog[data-agent-edit-dialog]`)
//! and the Meridian navigation dock & circle rituals (`nav[data-circles]`).

use leptos::prelude::*;

use crate::bootstrap::{CircleSummary, CosmosView, ShellBootstrap, UiNotice, circle_href};
use crate::group_threads::{CIRCLE_TITLE_MAX_CHARS, POST_THREADS_API_PATH, thread_item_api_path};
use crate::meridian::{
    BROWSER_GLYPH, ECLIPSE_GLYPH, NOVA_GLYPH, PERMISSIONS_GLYPH, POLE_GLYPH, ROUTINES_GLYPH,
    SEED_GLYPH, SPARK_GLYPH, TERMINAL_GLYPH, VAULT_GLYPH, WORKSPACE_GLYPH, inscription, orbit_svg,
    orbit_with_chosen_svg, seed_orbit_svg,
};
use crate::persona::{
    AGENT_DESCRIPTION_MAX_CHARS, AGENT_TITLE_MAX_CHARS, Hue, MoonCount, Persona, PersonaTraits,
    PlanetBody, TraitLevel, energy_descriptor, orbiter_morphology, rigor_descriptor,
    temperament_sentence, warmth_descriptor,
};
use crate::sigil::{CrewRank, sigil_style_vars, sigil_svg};

use super::{UI_AGENTS_PATH, UI_CIRCLES_PATH};

/// Seed of the genesis preview sigil before the user types a name.
pub const GENESIS_PREVIEW_SEED: &str = "genesis";

/// Persona dial shown as a genesis slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenesisTrait {
    Hue,
    Energy,
    Warmth,
    Rigor,
}

impl GenesisTrait {
    pub const ALL: [GenesisTrait; 4] = [
        GenesisTrait::Hue,
        GenesisTrait::Energy,
        GenesisTrait::Warmth,
        GenesisTrait::Rigor,
    ];

    /// Form field name (matches the persona JSON key).
    pub fn name(self) -> &'static str {
        match self {
            Self::Hue => "hue",
            Self::Energy => "energy",
            Self::Warmth => "warmth",
            Self::Rigor => "rigor",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hue => "Hue",
            Self::Energy => "Energy",
            Self::Warmth => "Warmth",
            Self::Rigor => "Rigor",
        }
    }

    /// Inclusive slider bounds, taken from the persona newtypes.
    pub fn max(self) -> u16 {
        match self {
            Self::Hue => Hue::MAX,
            Self::Energy | Self::Warmth | Self::Rigor => u16::from(TraitLevel::MAX),
        }
    }

    pub fn value(self, traits: &PersonaTraits) -> u16 {
        match self {
            Self::Hue => traits.hue.get(),
            Self::Energy => u16::from(traits.energy.get()),
            Self::Warmth => u16::from(traits.warmth.get()),
            Self::Rigor => u16::from(traits.rigor.get()),
        }
    }

    pub fn readout(self, traits: &PersonaTraits) -> String {
        match self {
            Self::Hue => format!("{}°", traits.hue.get()),
            Self::Energy => format!(
                "{} · {}%",
                energy_descriptor(traits.energy),
                traits.energy.get()
            ),
            Self::Warmth => format!(
                "{} · {}%",
                warmth_descriptor(traits.warmth),
                traits.warmth.get()
            ),
            Self::Rigor => format!(
                "{} · {}%",
                rigor_descriptor(traits.rigor),
                traits.rigor.get()
            ),
        }
    }

    pub fn poles(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Hue => ("0° Crimson", "180° Cyan", "360°"),
            Self::Energy => ("Measured", "Steady", "Kinetic"),
            Self::Warmth => ("Clinical", "Grounded", "Empathetic"),
            Self::Rigor => ("Exploratory", "Structured", "Exact"),
        }
    }
}

/// The persona dials: one native horizontal range input per persona trait with live readout.
fn persona_rays(prefix: &str, traits: &PersonaTraits) -> impl IntoView + use<> {
    GenesisTrait::ALL
        .into_iter()
        .map(|dial| {
            let id = format!("{prefix}-{}", dial.name());
            let label_for = id.clone();
            let ray = format!("genesis__dial genesis__dial--{}", dial.name());
            let readout = dial.readout(traits);
            let (min_pole, mid_pole, max_pole) = dial.poles();
            view! {
                <label class=ray for=label_for data-dial-readout=readout>
                    {inscription(dial.label().to_string())}
                    <input
                        id=id
                        type="range"
                        name=dial.name()
                        min="0"
                        max=dial.max().to_string()
                        step="1"
                        value=dial.value(traits).to_string()
                        data-genesis-trait=dial.name()
                    />
                    <span class="genesis__dial-poles" aria-hidden="true">
                        <span>{min_pole}</span>
                        <span>{mid_pole}</span>
                        <span>{max_pole}</span>
                    </span>
                </label>
            }
        })
        .collect_view()
}

fn morphology_controls(prefix: &str, rank: CrewRank, persona: &Persona) -> impl IntoView + use<> {
    let (current_body, current_moons) = orbiter_morphology(persona.seed(), persona.rigor());
    let is_sun = rank == CrewRank::Sun;
    let body_choices = PlanetBody::ALL
        .into_iter()
        .map(|kind| {
            let label = kind.short_label();
            let id = format!("{prefix}-body-{}", kind.name());
            let label_for = id.clone();
            let checked = kind == current_body;
            view! {
                <label class="genesis__pill" for=label_for>
                    <input
                        id=id
                        type="radio"
                        name="body"
                        value=kind.name()
                        checked=checked
                        disabled=is_sun
                        data-genesis-body=kind.name()
                    />
                    <span>{label}</span>
                </label>
            }
        })
        .collect_view();

    let moon_choices = (0..=MoonCount::MAX)
        .map(|count| {
            let id = format!("{prefix}-moons-{count}");
            let label_for = id.clone();
            let checked = current_moons.get() == count;
            let val = count.to_string();
            let val_attr = val.clone();
            let val_text = val.clone();
            view! {
                <label class="genesis__pill genesis__pill--moon" for=label_for>
                    <input
                        id=id
                        type="radio"
                        name="moons"
                        value=val
                        checked=checked
                        disabled=is_sun
                        data-genesis-moons=val_attr
                    />
                    <span>{val_text}</span>
                </label>
            }
        })
        .collect_view();

    view! {
        <div
            class="genesis__morphology"
            data-genesis-morphology
            role="group"
            aria-label="Celestial morphology"
        >
            <div class="genesis__morph-row genesis__morph-orbiter">
                <span class="genesis__morph-label">"World"</span>
                <div class="genesis__pills">{body_choices}</div>
            </div>
            <div class="genesis__morph-row genesis__morph-orbiter">
                <span class="genesis__morph-label">"Moons"</span>
                <div class="genesis__pills">{moon_choices}</div>
                <button
                    type="button"
                    class="genesis__reroll"
                    data-genesis-reroll
                    aria-label="Reroll surface and orbit"
                >
                    "↻ Reroll"
                </button>
            </div>
            <div class="genesis__morph-row genesis__morph-sun">
                <span class="genesis__morph-label">"Stellar Class"</span>
                <span class="genesis__sun-badge">"Helios · Primary Star"</span>
                <button
                    type="button"
                    class="genesis__reroll"
                    data-genesis-reroll
                    aria-label="Reroll stellar corona"
                >
                    "↻ Reroll"
                </button>
            </div>
            <input type="hidden" name="variant" value="0" data-genesis-variant/>
        </div>
    }
}

fn genesis_stage_summary(rank: CrewRank, persona: &Persona) -> String {
    let traits = persona.traits();
    let energy = format!(
        "{} {}%",
        energy_descriptor(traits.energy),
        traits.energy.get()
    );
    if rank == CrewRank::Sun {
        return format!("Helios · Primary Star · {}° · {energy}", traits.hue.get());
    }
    let (body, moons) = orbiter_morphology(persona.seed(), persona.rigor());
    let body_label = body.short_label();
    match moons.get() {
        0 => format!("{body_label} · {}° · {energy}", traits.hue.get()),
        1 => format!("{body_label} · 1 moon · {}° · {energy}", traits.hue.get()),
        n => format!(
            "{body_label} · {n} moons · {}° · {energy}",
            traits.hue.get()
        ),
    }
}

fn circle_stage_summary(chosen_names: &[&str], chosen_count: usize) -> String {
    if chosen_names.is_empty() {
        format!("{chosen_count} / 6")
    } else {
        format!("{} · {chosen_count} / 6", chosen_names.join(" · "))
    }
}

/// `dialog[data-agent-edit-dialog]`: in an agent's own view, the genesis console pre-filled with
/// that agent, its name shown but fixed at genesis — reshape it (`PATCH`), or let it fade (`DELETE`,
/// asked twice). The script opens it.
fn agent_edit(bootstrap: &ShellBootstrap) -> Option<impl IntoView + use<>> {
    let CosmosView::Intimate(agent_id) = &bootstrap.view else {
        return None;
    };
    let agent = bootstrap.agent(agent_id)?.clone();
    let traits = agent.persona.traits();
    let rank = bootstrap.rank_of(&agent.id);
    let path = crate::agents::agent_item_api_path(&agent.id);
    let name = agent.name.clone();
    let morph = morphology_controls("agent-edit", rank, &agent.persona);
    let summary = genesis_stage_summary(rank, &agent.persona);
    let temperament = temperament_sentence(&traits);
    let rank_label = if rank == CrewRank::Sun {
        "Helios · Primary Star"
    } else {
        "Orbiter · Specialist"
    };
    let workspace_path = format!("/workspace/{}", agent.id);
    Some(view! {
        <dialog
            class="genesis__dialog genesis__dialog--edit"
            data-agent-edit-dialog
            aria-label=format!("Reshape {name}")
        >
            <form
                class="genesis__form genesis__form--edit"
                data-genesis-form
                data-genesis-optimize-path=crate::agents::AGENTS_OPTIMIZE_PROFILE_API_PATH
                data-agent-edit-form
                data-agent-edit-path=path.clone()
                data-genesis-seed=agent.id.clone()
                data-genesis-rank=rank.name()
                style=sigil_style_vars(&agent.persona)
            >
                <div class="genesis__console">
                    <header class="genesis__header">
                        <div class="genesis__title-group">
                            <span class="genesis__title">{format!("Reshape · {name}")}</span>
                        </div>
                        <button
                            type="button"
                            class="genesis__close"
                            data-agent-edit-close
                            aria-label="Close"
                        >
                            "×"
                        </button>
                    </header>
                    <div class="genesis__columns">
                        <div class="genesis__identity">
                            <div class="genesis__pane-head">
                                <span class="genesis__pane-title">"Identity"</span>
                                <button
                                    type="button"
                                    class="genesis__optimize"
                                    data-genesis-optimize
                                    aria-label="Refine title and description"
                                >
                                    <span class="genesis__optimize-spark" aria-hidden="true">"✦"</span>
                                    <span class="genesis__optimize-label">"Refine"</span>
                                </button>
                            </div>
                            <div class="genesis__pane-body">
                                <p class="genesis__field genesis__field--name" data-agent-edit-name data-field-label="Name">
                                    {agent.name.clone()}
                                </p>
                                <label class="genesis__field genesis__field--title" data-field-label="Title">
                                    <span class="sr-only">"Title"</span>
                                    <input
                                        type="text"
                                        name="title"
                                        maxlength=AGENT_TITLE_MAX_CHARS.to_string()
                                        autocomplete="off"
                                        placeholder="Title"
                                        value=agent.title.clone()
                                    />
                                </label>
                                <label class="genesis__field genesis__field--description" data-field-label="Description">
                                    <span class="sr-only">"Description"</span>
                                    <textarea
                                        name="description"
                                        rows="4"
                                        maxlength=AGENT_DESCRIPTION_MAX_CHARS.to_string()
                                        placeholder="Description"
                                    >
                                        {agent.description.clone()}
                                    </textarea>
                                </label>
                                <div class="genesis__identity-notes">
                                    <p class="genesis__identity-hint">
                                        "Click Refine to sharpen the title and mission from the current persona dials."
                                    </p>
                                    <dl class="genesis__specs">
                                        <div class="genesis__spec-row">
                                            <dt>"Rank"</dt>
                                            <dd>{rank_label}</dd>
                                        </div>
                                        <div class="genesis__spec-row">
                                            <dt>"Workspace"</dt>
                                            <dd class="genesis__spec-mono">{workspace_path}</dd>
                                        </div>
                                        <div class="genesis__spec-row">
                                            <dt>"Identity"</dt>
                                            <dd>"Name fixed · Profile & persona update live"</dd>
                                        </div>
                                    </dl>
                                </div>
                            </div>
                        </div>
                        <div class="genesis__forge">
                            <div class="genesis__pane-head">
                                <span class="genesis__pane-title">"Persona"</span>
                            </div>
                            <div class="genesis__stage">
                                <div class="genesis__viewport" data-genesis-viewport></div>
                                <div class="genesis__stage-caption">
                                    <span class="genesis__stage-summary" data-genesis-summary=summary></span>
                                </div>
                            </div>
                            <div class="genesis__pane-body">
                                {morph}
                                <fieldset class="genesis__dials genesis__compass">
                                    <legend class="sr-only">"Persona"</legend>
                                    {persona_rays("agent-edit", &traits)}
                                </fieldset>
                                <div class="genesis__temperament">
                                    <span class="genesis__temperament-label">"Behavioral profile"</span>
                                    <p class="genesis__temperament-text" data-genesis-temperament=temperament></p>
                                </div>
                            </div>
                        </div>
                    </div>
                    <p class="genesis__error" data-agent-edit-error role="alert" hidden>
                        "This shape was refused: the title and description must fit."
                    </p>
                    <footer class="genesis__footer genesis__footer--edit">
                        <div class="genesis__fade" data-agent-fade data-agent-delete-path=path.clone()>
                            <button type="button" class="genesis__fade-ask" data-agent-fade-ask>
                                <span class="meridian__glyph-slot" inner_html=SPARK_GLYPH></span>
                                {inscription(format!("Let {name} fade"))}
                            </button>
                            <p class="genesis__fade-confirm" data-agent-fade-confirm hidden>
                                <span>{format!("Fade {name} forever?")}</span>
                                <button type="button" class="genesis__fade-yes" data-agent-fade-yes>
                                    {inscription("Fade".to_string())}
                                </button>
                                <button type="button" class="genesis__fade-keep" data-agent-fade-keep>
                                    {inscription("Keep".to_string())}
                                </button>
                            </p>
                            <p class="genesis__error" data-agent-fade-refused role="alert" hidden>
                                {format!(
                                    "{name} holds a circle of two together: delete that circle or add a member first."
                                )}
                            </p>
                        </div>
                        <button type="submit" class="genesis__submit">
                            <span class="meridian__glyph-slot" inner_html=NOVA_GLYPH></span>
                            {inscription("Reshape".to_string())}
                        </button>
                    </footer>
                </div>
            </form>
        </dialog>
    })
}

/// `section[data-genesis]`: give birth to an agent; open by default on an empty crew.
///
/// The form sits in a `<dialog open>` inside a `<details>`, so without script it unfolds inline;
/// the script reopens the same dialog as a modal (native focus trap and Esc) once a crew exists.
/// The ritual's own summary is visually hidden once a crew exists — [`circles_nav`]'s "New agent"
/// link (`#genesis-ritual`) is the entry point then, and still forces the details open natively
/// (no script required) since the anchor targets it directly.
pub fn genesis(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let traits = PersonaTraits::BALANCED;
    let preview = Persona::new(GENESIS_PREVIEW_SEED, traits);
    let rank = bootstrap.newborn_rank();
    let rays = persona_rays("genesis", &traits);
    let morph = morphology_controls("genesis", rank, &preview);
    let summary = genesis_stage_summary(rank, &preview);
    let temperament = temperament_sentence(&traits);
    let rank_label = if rank == CrewRank::Sun {
        "Helios · Primary Star · Circle Lead"
    } else {
        "Orbiter · Specialist"
    };
    let footer_note = if rank == CrewRank::Sun {
        "Primary star · Leads every circle"
    } else {
        "Isolated workspace & per-agent sandbox"
    };
    view! {
        <section class="genesis" data-genesis aria-label="Genesis">
            <details class="genesis__ritual" open=bootstrap.agents.is_empty() id="genesis-ritual">
                <summary class="genesis__summary">
                    {inscription("Give birth to an agent".to_string())}
                </summary>
                <dialog class="genesis__dialog" data-genesis-dialog open aria-label="Genesis">
                    <form
                        method="post"
                        action=UI_AGENTS_PATH
                        data-agent-create-form=""
                        data-agent-create-post-path=crate::agents::AGENTS_API_PATH
                        data-genesis-optimize-path=crate::agents::AGENTS_OPTIMIZE_PROFILE_API_PATH
                        data-genesis-rank=rank.name()
                        data-genesis-form
                        data-ui-error-code=UiNotice::AgentRejected.code()
                        class="genesis__form"
                        style=sigil_style_vars(&preview)
                    >
                        <div class="genesis__console">
                            <header class="genesis__header">
                                <div class="genesis__title-group">
                                    <span class="genesis__title">"New Agent"</span>
                                </div>
                                <button
                                    type="button"
                                    class="genesis__close"
                                    data-genesis-close
                                    aria-label="Close genesis"
                                    hidden
                                >
                                    "×"
                                </button>
                            </header>
                            <div class="genesis__columns">
                                <div class="genesis__identity">
                                    <div class="genesis__pane-head">
                                        <span class="genesis__pane-title">"Identity"</span>
                                        <button
                                            type="button"
                                            class="genesis__optimize"
                                            data-genesis-optimize
                                            aria-label="Refine title and description"
                                        >
                                            <span class="genesis__optimize-spark" aria-hidden="true">"✦"</span>
                                            <span class="genesis__optimize-label">"Refine"</span>
                                        </button>
                                    </div>
                                    <div class="genesis__pane-body">
                                        <label class="genesis__field genesis__field--name" data-field-label="Name">
                                            <span class="sr-only">"Name"</span>
                                            <input
                                                type="text"
                                                name="name"
                                                required
                                                autocomplete="off"
                                                placeholder="Name"
                                                data-agent-create-name
                                            />
                                        </label>
                                        <label class="genesis__field genesis__field--title" data-field-label="Title">
                                            <span class="sr-only">"Title"</span>
                                            <input
                                                type="text"
                                                name="title"
                                                maxlength=AGENT_TITLE_MAX_CHARS.to_string()
                                                autocomplete="off"
                                                placeholder="Title"
                                            />
                                        </label>
                                        <label class="genesis__field genesis__field--description" data-field-label="Description">
                                            <span class="sr-only">"Description"</span>
                                            <textarea
                                                name="description"
                                                rows="4"
                                                maxlength=AGENT_DESCRIPTION_MAX_CHARS.to_string()
                                                placeholder="Description"
                                            ></textarea>
                                        </label>
                                        <div class="genesis__identity-notes">
                                            <p class="genesis__identity-hint">
                                                "Draft a rough role or leave blank, then click Refine to polish title and mission."
                                            </p>
                                            <dl class="genesis__specs">
                                                <div class="genesis__spec-row">
                                                    <dt>"Rank"</dt>
                                                    <dd>{rank_label}</dd>
                                                </div>
                                                <div class="genesis__spec-row">
                                                    <dt>"Workspace"</dt>
                                                    <dd class="genesis__spec-mono">"/workspace/<id>"</dd>
                                                </div>
                                                <div class="genesis__spec-row">
                                                    <dt>"Sandbox"</dt>
                                                    <dd>"Per-agent UID · Shell Ask by default"</dd>
                                                </div>
                                            </dl>
                                        </div>
                                    </div>
                                </div>
                                <div class="genesis__forge">
                                    <div class="genesis__pane-head">
                                        <span class="genesis__pane-title">"Persona"</span>
                                    </div>
                                    <div class="genesis__stage">
                                        <div class="genesis__viewport" data-genesis-viewport></div>
                                        <div class="genesis__stage-caption">
                                            <span class="genesis__stage-summary" data-genesis-summary=summary></span>
                                        </div>
                                    </div>
                                    <div class="genesis__pane-body">
                                        {morph}
                                        <fieldset class="genesis__dials genesis__compass">
                                            <legend class="sr-only">"Persona"</legend>
                                            {rays}
                                        </fieldset>
                                        <div class="genesis__temperament">
                                            <span class="genesis__temperament-label">"Behavioral profile"</span>
                                            <p class="genesis__temperament-text" data-genesis-temperament=temperament></p>
                                        </div>
                                    </div>
                                </div>
                            </div>
                            <p class="genesis__error" data-agent-create-error="name-taken" role="alert" hidden>
                                {UiNotice::AgentNameTaken.message()}
                            </p>
                            <p class="genesis__error" data-agent-create-error="rejected" role="alert" hidden>
                                {UiNotice::AgentRejected.message()}
                            </p>
                            <p class="genesis__error" data-agent-create-error="unavailable" role="alert" hidden>
                                "Could not create the agent right now. Try again in a moment."
                            </p>
                            <footer class="genesis__footer">
                                <span class="genesis__footer-note">{footer_note}</span>
                                <button type="submit" data-agent-create-submit class="genesis__submit">
                                    <span class="meridian__glyph-slot" inner_html=NOVA_GLYPH></span>
                                    {inscription("Breathe life".to_string())}
                                </button>
                            </footer>
                        </div>
                    </form>
                </dialog>
            </details>
            {agent_edit(bootstrap)}
        </section>
    }
}

/// The nova's "New agent" entry.
fn new_agent_entry() -> AnyView {
    view! {
        <a
            href="#genesis-ritual"
            class="circles__create-item meridian__station"
            data-circles-create-agent
            draggable="false"
        >
            <span class="meridian__glyph-slot" inner_html=SPARK_GLYPH></span>
            {inscription("New agent".to_string())}
        </a>
    }
    .into_any()
}

fn circle_member_label(
    bootstrap: &ShellBootstrap,
    agent: &crate::agents_model::AgentListItem,
    is_member: bool,
) -> impl IntoView + use<> {
    let rank = bootstrap.rank_of(&agent.id);
    let is_sun = rank == CrewRank::Sun;
    let checked = is_member || is_sun;
    let has_title = !agent.title.is_empty();
    let title = agent.title.clone();
    view! {
        <label class="circle-form__member" style=sigil_style_vars(&agent.persona)>
            <input
                type="checkbox"
                name="members"
                value=agent.id.clone()
                checked=checked
                data-sun-member=is_sun.then_some("")
                class="sr-only"
            />
            <span
                class="circle-form__sigil"
                inner_html=sigil_svg(&agent.persona, rank)
            ></span>
            <span class="circle-form__card-body">
                <span class="circle-form__card-name">{inscription(agent.name.clone())}</span>
                {has_title.then(|| view! {
                    <span class="circle-form__card-title">{title}</span>
                })}
            </span>
        </label>
    }
}

fn circle_council_slot(
    bootstrap: &ShellBootstrap,
    agent: &crate::agents_model::AgentListItem,
    is_member: bool,
) -> impl IntoView + use<> {
    let rank = bootstrap.rank_of(&agent.id);
    let is_sun = rank == CrewRank::Sun;
    let checked = is_member || is_sun;
    let has_title = !agent.title.is_empty();
    let title = agent.title.clone();
    let remove_label = format!("Remove {}", agent.name);
    let remove_id = agent.id.clone();
    view! {
        <div
            class="circle-form__slot"
            role="listitem"
            data-circle-slot=agent.id.clone()
            data-chosen=checked.then_some("")
            hidden=!checked
            style=sigil_style_vars(&agent.persona)
        >
            <span class="circle-form__slot-dot"></span>
            <span class="circle-form__slot-info">
                <span class="circle-form__slot-name">{agent.name.clone()}</span>
                {has_title.then(|| view! {
                    <span class="circle-form__slot-role">{title}</span>
                })}
            </span>
            {(!is_sun).then(|| view! {
                <button
                    type="button"
                    class="circle-form__slot-remove"
                    data-circle-slot-remove=remove_id
                    aria-label=remove_label
                >
                    "×"
                </button>
            })}
        </div>
    }
}

/// `nav[data-circles]`: the meridian — pole star (Cosmos), one orbit per circle, then the nova
/// (create menu) and the circle ritual it opens.
///
/// "New agent" and "New circle" are plain anchors to the ritual's own `<details>` id — clicking
/// one natively forces that `<details>` open (no script required) even though its own summary is
/// visually hidden once a crew exists; the script upgrades this into a modal / smooth reveal.
pub fn circles_nav(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let field_current = bootstrap.view == CosmosView::Field;
    let rows = bootstrap
        .sorted_circles()
        .into_iter()
        .map(|circle| circle_row(bootstrap, circle))
        .collect_view();
    let members = bootstrap
        .agents
        .iter()
        .map(|agent| view! { <li>{circle_member_label(bootstrap, agent, false)}</li> })
        .collect_view();
    let slots = bootstrap
        .agents
        .iter()
        .map(|agent| circle_council_slot(bootstrap, agent, false))
        .collect_view();
    let seed_moons: Vec<(&str, Hue)> = bootstrap
        .agents
        .iter()
        .map(|agent| (agent.id.as_str(), agent.persona.hue()))
        .collect();
    let seed_orbit = seed_orbit_svg(&seed_moons);
    let sun_style = bootstrap
        .agents
        .first()
        .map(|sun| sigil_style_vars(&sun.persona))
        .unwrap_or_default();
    let init_chosen_count = usize::from(!bootstrap.agents.is_empty());
    let init_count_badge = format!("{init_chosen_count} / 6");
    let init_chosen_names: Vec<&str> = bootstrap
        .agents
        .first()
        .map(|sun| vec![sun.name.as_str()])
        .unwrap_or_default();
    let init_circle_summary = circle_stage_summary(&init_chosen_names, init_chosen_count);
    let workspace_hue = bootstrap.workspace_tool_hue();
    let terminal_hue = bootstrap.terminal_tool_hue();
    let browser_hue = bootstrap.browser_tool_hue();
    let (routines_state, routines_hue) = bootstrap.routines_tool_activity();
    let (vault_state, vault_hue) = bootstrap.vault_tool_activity();
    let active_tools_map: std::collections::BTreeMap<&str, &str> = bootstrap
        .presence
        .iter()
        .filter_map(|(agent_id, p)| {
            (p.presence == krewos_events::Presence::Tool)
                .then_some(p.tool_name.as_deref())
                .flatten()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| (agent_id.as_str(), name))
        })
        .collect();
    let active_agent_tools = (!active_tools_map.is_empty())
        .then(|| serde_json::to_string(&active_tools_map).ok())
        .flatten();
    view! {
        <nav class="circles meridian" data-circles aria-label="Circles">
            <div class="circles__bar">
                <a
                    href="/"
                    class="circles__field meridian__station"
                    data-view-link="field"
                    draggable="false"
                    aria-current=field_current.then_some("page")
                >
                    <span class="meridian__glyph-slot" inner_html=POLE_GLYPH></span>
                    {inscription("Cosmos".to_string())}
                </a>
            </div>
            <ul class="circles__rows" data-circles-list role="list">{rows}</ul>
            <details class="circles__create" data-circles-create>
                <summary class="circles__create-trigger meridian__station" aria-label="Create">
                    <span class="meridian__glyph-slot" inner_html=NOVA_GLYPH></span>
                    {inscription("Create".to_string())}
                </summary>
                <ul class="circles__create-menu" role="list">
                    <li>{new_agent_entry()}</li>
                    <li>
                        <a
                            href="#circle-form"
                            class="circles__create-item meridian__station"
                            data-circles-create-circle
                            draggable="false"
                        >
                            <span class="meridian__glyph-slot" inner_html=SEED_GLYPH></span>
                            {inscription("New circle".to_string())}
                        </a>
                    </li>
                </ul>
            </details>
            <details id="circle-form" class="circle-form">
                <summary class="circle-form__summary">"Form a circle"</summary>
                <div
                    class="genesis__dialog circle-form__dialog"
                    role="dialog"
                    data-circle-dialog
                    aria-label="Form a circle"
                >
                    <form
                        method="post"
                        action=UI_CIRCLES_PATH
                        data-group-create-form=""
                        data-group-create-post-path=POST_THREADS_API_PATH
                        data-ui-error-code=UiNotice::CircleRejected.code()
                        class="circles__rename-form meridian__station"
                        style=sun_style
                    >
                        <div class="genesis__console circles__rename-drawer circle-form__form">
                            <header class="genesis__header">
                                <div class="genesis__title-group">
                                    <span class="genesis__title">"New Circle"</span>
                                </div>
                                <button
                                    type="button"
                                    class="genesis__close circle-form__close"
                                    data-circle-form-close
                                    aria-label="Cancel circle"
                                    hidden
                                >
                                    "×"
                                </button>
                            </header>
                            <div class="genesis__columns">
                                <div class="genesis__identity circle-form__identity">
                                    <div class="genesis__pane-head">
                                        <span class="genesis__pane-title">"Council"</span>
                                        <span
                                            class="genesis__pane-meta circle-form__count"
                                            data-circle-count=init_count_badge
                                        ></span>
                                    </div>
                                    <div class="circle-form__stage">
                                        <div class="circle-form__viewport" data-circle-viewport></div>
                                        <div class="circle-form__stage-bar">
                                            <span
                                                class="meridian__glyph-slot circle-form__orbit-dial"
                                                inner_html=seed_orbit
                                            ></span>
                                            <span
                                                class="circle-form__stage-summary"
                                                data-circle-summary=init_circle_summary
                                            ></span>
                                        </div>
                                    </div>
                                    <div class="genesis__pane-body">
                                        <div class="circles__rename-head">
                                            <span class="circles__rename-field">
                                                <span class="circle-form__field-label">"Circle name"</span>
                                                <input
                                                    type="text"
                                                    name="title"
                                                    class="circles__rename-input"
                                                    data-circle-create-input
                                                    value=""
                                                    placeholder="Circle name"
                                                    maxlength=CIRCLE_TITLE_MAX_CHARS.to_string()
                                                    autocomplete="off"
                                                    aria-label="Circle name"
                                                />
                                            </span>
                                        </div>
                                        <div class="circle-form__council">
                                            <div class="circle-form__slots" role="list">
                                                {slots}
                                            </div>
                                        </div>
                                    </div>
                                </div>
                                <div class="genesis__forge circle-form__roster">
                                    <div class="genesis__pane-head">
                                        <span class="genesis__pane-title">"Crew"</span>
                                        <div class="circle-form__roster-actions">
                                            <button
                                                type="button"
                                                class="genesis__reroll"
                                                data-circle-select-all
                                            >
                                                "Select all"
                                            </button>
                                            <button
                                                type="button"
                                                class="genesis__reroll"
                                                data-circle-select-reset
                                            >
                                                "Reset"
                                            </button>
                                        </div>
                                    </div>
                                    <div class="genesis__pane-body">
                                        <ul class="circle-form__members" role="list">{members}</ul>
                                    </div>
                                </div>
                            </div>
                            <p class="genesis__error" data-circle-form-error="members" role="alert" hidden>
                                {UiNotice::CircleRejected.message()}
                            </p>
                            <p class="genesis__error" data-circle-form-error="title" role="alert" hidden>
                                "Circle name is invalid: check its length and characters."
                            </p>
                            <p class="genesis__error" data-circle-form-error="rejected" role="alert" hidden>
                                "This circle could not be saved. Check the name and selected crew."
                            </p>
                            <footer class="genesis__footer">
                                <span class="genesis__footer-note">"Shared group canal · Helios + selected crew"</span>
                                <button type="submit" class="circle-form__submit">
                                    <span class="meridian__glyph-slot" inner_html=SEED_GLYPH></span>
                                    {inscription("Form circle".to_string())}
                                </button>
                            </footer>
                        </div>
                    </form>
                </div>
            </details>
            <div
                class="circles__tools"
                data-circles-tools
                data-active-agent-tools=active_agent_tools
                data-meridian-shortcut-os="default"
                role="group"
                aria-label="Tools"
            >
                <button
                    type="button"
                    class="circles__browser meridian__station"
                    data-circles-browser
                    data-meridian-tool="browser"
                    aria-haspopup="dialog"
                    data-tool-state=browser_hue.map(|_| "busy")
                    style=browser_hue.map(|h| format!("--sigil-hue:{h};"))
                >
                    <span class="meridian__glyph-slot" inner_html=BROWSER_GLYPH></span>
                    {inscription("Browser".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
                <button
                    type="button"
                    class="circles__workspace meridian__station"
                    data-circles-workspace
                    data-meridian-tool="workspace"
                    aria-haspopup="dialog"
                    data-tool-state=workspace_hue.map(|_| "busy")
                    style=workspace_hue.map(|h| format!("--sigil-hue:{h};"))
                >
                    <span class="meridian__glyph-slot" inner_html=WORKSPACE_GLYPH></span>
                    {inscription("Explorer".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
                <button
                    type="button"
                    class="circles__permissions meridian__station"
                    data-circles-permissions
                    data-meridian-tool="permissions"
                    aria-haspopup="dialog"
                >
                    <span class="meridian__glyph-slot" inner_html=PERMISSIONS_GLYPH></span>
                    {inscription("Permissions".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
                <button
                    type="button"
                    class="circles__routines meridian__station"
                    data-circles-routines
                    data-meridian-tool="routines"
                    aria-haspopup="dialog"
                    data-tool-state=routines_state
                    style=routines_hue.map(|h| format!("--sigil-hue:{h};"))
                >
                    <span class="meridian__glyph-slot" inner_html=ROUTINES_GLYPH></span>
                    {inscription("Routines".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
                <button
                    type="button"
                    class="circles__terminal meridian__station"
                    data-circles-terminal
                    data-meridian-tool="terminal"
                    data-tool-shortcut-target=""
                    aria-keyshortcuts="Control+J Meta+J"
                    title="Toggle Terminal / Chat (Ctrl+J)"
                    aria-haspopup="dialog"
                    data-tool-state=terminal_hue.map(|_| "busy")
                    style=terminal_hue.map(|h| format!("--sigil-hue:{h};"))
                >
                    <span class="meridian__glyph-slot" inner_html=TERMINAL_GLYPH></span>
                    {inscription("Terminal".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
                <button
                    type="button"
                    class="circles__vault meridian__station"
                    data-circles-vault
                    data-meridian-tool="vault"
                    aria-haspopup="dialog"
                    data-tool-state=vault_state
                    style=vault_hue.map(|h| format!("--sigil-hue:{h};"))
                >
                    <span class="meridian__glyph-slot" inner_html=VAULT_GLYPH></span>
                    {inscription("Vault".to_string())}
                    <kbd class="meridian__shortcut">
                        <span class="meridian__shortcut-default">"Ctrl+J"</span>
                        <span class="meridian__shortcut-mac">"⌘J"</span>
                    </kbd>
                </button>
            </div>
            <form action="/logout" method="post" class="circles__logout">
                <button type="submit" class="circles__logout-button meridian__station">
                    <span class="meridian__glyph-slot" inner_html=ECLIPSE_GLYPH></span>
                    {inscription("Sign out".to_string())}
                </button>
            </form>
        </nav>
    }
}

fn circle_row(bootstrap: &ShellBootstrap, circle: &CircleSummary) -> impl IntoView + use<> {
    let current = bootstrap.view == CosmosView::Circle(circle.id.clone());
    let label = bootstrap.circle_label(circle);
    let auto_label = bootstrap.circle_auto_label(circle);
    let moons: Vec<Hue> = circle
        .member_ids
        .iter()
        .filter_map(|id| bootstrap.agent(id))
        .map(|agent| agent.persona.hue())
        .collect();
    let seed_moons: Vec<(&str, Hue)> = bootstrap
        .agents
        .iter()
        .map(|agent| (agent.id.as_str(), agent.persona.hue()))
        .collect();
    let header_orbit = orbit_with_chosen_svg(&circle.id, &seed_moons, &circle.member_ids);
    let members = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let is_member = circle.member_ids.iter().any(|id| id == &agent.id);
            circle_member_label(bootstrap, agent, is_member)
        })
        .collect_view();
    let slots = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let is_member = circle.member_ids.iter().any(|id| id == &agent.id);
            circle_council_slot(bootstrap, agent, is_member)
        })
        .collect_view();
    let chosen_names: Vec<&str> = bootstrap
        .agents
        .iter()
        .enumerate()
        .filter(|(idx, agent)| *idx == 0 || circle.member_ids.iter().any(|id| id == &agent.id))
        .map(|(_, agent)| agent.name.as_str())
        .collect();
    let chosen_count = chosen_names.len();
    let circle_summary = circle_stage_summary(&chosen_names, chosen_count);
    let sun_style = bootstrap
        .agents
        .first()
        .map(|sun| sigil_style_vars(&sun.persona))
        .unwrap_or_default();
    let count_badge = format!("{chosen_count} / 6");
    let reshape_title = format!("Reshape · {label}");
    let circle_members = circle.member_ids.join(" ");
    view! {
        <li
            class="circles__row"
            data-circle-row
            data-circle-id=circle.id.clone()
            data-circle-members=circle_members
            data-circle-thread-path=thread_item_api_path(&circle.id)
        >
            <a
                href=circle_href(&circle.id)
                data-circle-link
                draggable="false"
                aria-current=current.then_some("page")
                class="circles__link meridian__station"
            >
                <span class="meridian__glyph-slot" inner_html=orbit_svg(&circle.id, &moons)></span>
                {inscription(label.clone())}
            </a>
            <div
                class="genesis__dialog circle-form__dialog circle-form__dialog--edit"
                role="dialog"
                data-circle-rename-dialog
                aria-label=format!("Reshape {label}")
            >
                <form
                    method="post"
                    action=UI_CIRCLES_PATH
                    class="circles__rename-form meridian__station"
                    data-circle-rename-form
                    style=sun_style
                    hidden
                >
                    <input type="hidden" name="thread_id" value=circle.id.clone() />
                    <div class="genesis__console circles__rename-drawer circle-form__form">
                        <header class="genesis__header">
                            <div class="genesis__title-group">
                                <span class="genesis__title">{reshape_title}</span>
                            </div>
                            <button
                                type="button"
                                class="genesis__close circle-form__close"
                                data-circle-rename-close
                                aria-label="Cancel circle edit"
                            >
                                "×"
                            </button>
                        </header>
                        <div class="genesis__columns">
                            <div class="genesis__identity circle-form__identity">
                                <div class="genesis__pane-head">
                                    <span class="genesis__pane-title">"Council"</span>
                                    <span
                                        class="genesis__pane-meta circle-form__count"
                                        data-circle-count=count_badge
                                    ></span>
                                </div>
                                <div class="circle-form__stage">
                                    <div class="circle-form__viewport" data-circle-viewport></div>
                                    <div class="circle-form__stage-bar">
                                        <span
                                            class="meridian__glyph-slot circle-form__orbit-dial"
                                            inner_html=header_orbit
                                        ></span>
                                        <span
                                            class="circle-form__stage-summary"
                                            data-circle-summary=circle_summary
                                        ></span>
                                    </div>
                                </div>
                                <div class="genesis__pane-body">
                                    <div class="circles__rename-head">
                                        <span class="circles__rename-field">
                                            <span class="circle-form__field-label">"Circle name"</span>
                                            <input
                                                type="text"
                                                name="title"
                                                class="circles__rename-input"
                                                data-circle-rename-input
                                                value=circle.title.clone()
                                                placeholder=auto_label
                                                maxlength=CIRCLE_TITLE_MAX_CHARS.to_string()
                                                autocomplete="off"
                                                aria-label="Circle name"
                                            />
                                        </span>
                                    </div>
                                    <div class="circle-form__council">
                                        <div class="circle-form__slots" role="list">
                                            {slots}
                                        </div>
                                    </div>
                                </div>
                            </div>
                            <div class="genesis__forge circle-form__roster">
                                <div class="genesis__pane-head">
                                    <span class="genesis__pane-title">"Crew"</span>
                                    <div class="circle-form__roster-actions">
                                        <button
                                            type="button"
                                            class="genesis__reroll"
                                            data-circle-select-all
                                        >
                                            "Select all"
                                        </button>
                                        <button
                                            type="button"
                                            class="genesis__reroll"
                                            data-circle-select-reset
                                        >
                                            "Reset"
                                        </button>
                                    </div>
                                </div>
                                <div class="genesis__pane-body">
                                    <div class="circle-form__members" role="group" aria-label="Circle members">
                                        {members}
                                    </div>
                                </div>
                            </div>
                        </div>
                        <p class="genesis__error" data-circle-form-error="members" role="alert" hidden>
                            {UiNotice::CircleRejected.message()}
                        </p>
                        <p class="genesis__error" data-circle-form-error="title" role="alert" hidden>
                            "Circle name is invalid: check its length and characters."
                        </p>
                        <p class="genesis__error" data-circle-form-error="rejected" role="alert" hidden>
                            "This circle could not be saved. Check the name and selected crew."
                        </p>
                        <footer class="genesis__footer genesis__footer--edit">
                            <div class="circles__fade" data-circle-fade>
                                <button
                                    type="button"
                                    class="circles__fade-ask"
                                    data-circle-delete
                                    aria-label="Delete circle"
                                >
                                    <span class="meridian__glyph-slot" inner_html=ECLIPSE_GLYPH></span>
                                    {inscription("Dissolve circle".to_string())}
                                </button>
                                <p class="circles__fade-confirm" data-circle-delete-confirm hidden>
                                    <span>"Dissolve this circle?"</span>
                                    <button
                                        type="button"
                                        class="circles__fade-yes"
                                        data-circle-delete-yes
                                    >
                                        {inscription("Dissolve".to_string())}
                                    </button>
                                    <button
                                        type="button"
                                        class="circles__fade-keep"
                                        data-circle-delete-keep
                                    >
                                        {inscription("Keep".to_string())}
                                    </button>
                                </p>
                            </div>
                            <button type="submit" class="circle-form__submit">
                                <span class="meridian__glyph-slot" inner_html=SEED_GLYPH></span>
                                {inscription("Save circle".to_string())}
                            </button>
                        </footer>
                    </div>
                </form>
            </div>
            <button
                type="button"
                class="circles__icon"
                data-circle-rename
                aria-label="Rename circle"
            >
                "✎"
            </button>
        </li>
    }
}
