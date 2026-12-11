//! Consolidated integration test suite for `krewos-web` (SSR views, CSS/JS contracts, and Node VM harnesses).

#[path = "integration/agent_edit_ssr.rs"]
mod agent_edit_ssr;
#[path = "integration/attachments_contract.rs"]
mod attachments_contract;
#[path = "integration/auth_ux_ssr.rs"]
mod auth_ux_ssr;
#[path = "integration/browser_console_ssr.rs"]
mod browser_console_ssr;
#[path = "integration/chat_composer_post_turn.rs"]
mod chat_composer_post_turn;
#[path = "integration/circle_order.rs"]
mod circle_order;
#[path = "integration/circle_rename_ssr.rs"]
mod circle_rename_ssr;
#[path = "integration/circle_ritual_ssr.rs"]
mod circle_ritual_ssr;
#[path = "integration/constellation_layout.rs"]
mod constellation_layout;
#[path = "integration/constellation_threads_ssr.rs"]
mod constellation_threads_ssr;
#[path = "integration/contrast_tokens.rs"]
mod contrast_tokens;
#[path = "integration/cosmos_ssr.rs"]
mod cosmos_ssr;
#[path = "integration/diff_card_ssr.rs"]
mod diff_card_ssr;
#[path = "integration/genesis_ssr.rs"]
mod genesis_ssr;
#[path = "integration/image_attachments_ssr.rs"]
mod image_attachments_ssr;
#[path = "integration/meridian_ssr.rs"]
mod meridian_ssr;
#[path = "integration/orrery_contract.rs"]
mod orrery_contract;
#[path = "integration/orrery_loader_ssr.rs"]
mod orrery_loader_ssr;
#[path = "integration/orrery_vendor.rs"]
mod orrery_vendor;
#[path = "integration/permissions_console_ssr.rs"]
mod permissions_console_ssr;
#[path = "integration/presence_css_contract.rs"]
mod presence_css_contract;
#[path = "integration/routines_console_ssr.rs"]
mod routines_console_ssr;
#[path = "integration/shell_js_modules.rs"]
mod shell_js_modules;
#[path = "integration/shell_polish_css.rs"]
mod shell_polish_css;
#[path = "integration/shell_progressive.rs"]
mod shell_progressive;
#[path = "integration/sigil_contract.rs"]
mod sigil_contract;
#[path = "integration/souffle_stream_ssr.rs"]
mod souffle_stream_ssr;
#[path = "integration/souffle_turn_rejection.rs"]
mod souffle_turn_rejection;
#[path = "integration/stream_contract.rs"]
mod stream_contract;
#[path = "integration/stream_markdown_ssr.rs"]
mod stream_markdown_ssr;
#[path = "integration/terminal_console_ssr.rs"]
mod terminal_console_ssr;
#[path = "integration/typography_ssr.rs"]
mod typography_ssr;
#[path = "integration/utterance_turn_failure_ssr.rs"]
mod utterance_turn_failure_ssr;
#[path = "integration/vault_console_ssr.rs"]
mod vault_console_ssr;
#[path = "integration/whispers_ssr.rs"]
mod whispers_ssr;
#[path = "integration/workspace_explorer_ssr.rs"]
mod workspace_explorer_ssr;
#[path = "integration/xterm_vendor.rs"]
mod xterm_vendor;
