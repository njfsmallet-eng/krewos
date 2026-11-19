//! Server-Sent Events stream of `krewos_events::RuntimeEvent`.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::{self, Stream, StreamExt};
use krewos_events::{EventsResyncRequired, ResyncReason, RuntimeEvent};
use serde::Deserialize;
use std::convert::Infallible;

use crate::api_state::RuntimeApiState;
use crate::store::OutboxReplay;
use crate::tool_bus::BusRecvItem;

#[derive(Debug, Default, Deserialize)]
pub struct EventsQuery {
    pub after: Option<u64>,
    pub cursor: Option<u64>,
}

fn resolve_requested_cursor(headers: &HeaderMap, query: &EventsQuery) -> Option<u64> {
    if let Some(raw) = headers.get("last-event-id").and_then(|v| v.to_str().ok())
        && let Ok(parsed) = raw.trim().parse::<u64>()
    {
        return Some(parsed);
    }
    query.after.or(query.cursor)
}

/// SSE endpoint the UI subscribes to for bus events (`GET /api/events`).
pub async fn stream_events(
    State(state): State<RuntimeApiState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let live_rx = state.event_bus().subscribe_with_loss();
    let requested_cursor = resolve_requested_cursor(&headers, &query);

    let mut initial_events: Vec<Result<Event, Infallible>> = Vec::new();
    let mut last_sent_seq: u64 = 0;

    if let Some(cursor) = requested_cursor {
        last_sent_seq = cursor;
        if state.has_sqlite_store()
            && let Ok(replay) = state
                .call_store(move |store| store.outbox_replay_since(cursor))
                .await
        {
            match replay {
                OutboxReplay::Events {
                    events,
                    latest_cursor,
                } => {
                    for item in events {
                        initial_events.push(runtime_event_to_sse(Some(item.seq), item.event));
                    }
                    last_sent_seq = latest_cursor;
                }
                OutboxReplay::CursorAhead { latest_cursor } => {
                    last_sent_seq = latest_cursor;
                    initial_events.push(runtime_event_to_sse(
                        (latest_cursor > 0).then_some(latest_cursor),
                        RuntimeEvent::EventsResyncRequired(EventsResyncRequired {
                            reason: ResyncReason::CursorAhead,
                            skipped: 0,
                            latest_cursor,
                        }),
                    ));
                }
                OutboxReplay::CursorExpired {
                    skipped,
                    latest_cursor,
                } => {
                    last_sent_seq = latest_cursor;
                    initial_events.push(runtime_event_to_sse(
                        (latest_cursor > 0).then_some(latest_cursor),
                        RuntimeEvent::EventsResyncRequired(EventsResyncRequired {
                            reason: ResyncReason::CursorExpired,
                            skipped,
                            latest_cursor,
                        }),
                    ));
                }
            }
        }
    }

    let bus_for_live = state.event_bus().clone();
    let high_water = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(last_sent_seq));
    let live_stream = live_rx.filter_map(move |item| {
        let bus = bus_for_live.clone();
        let high_water = std::sync::Arc::clone(&high_water);
        async move {
            match item {
                BusRecvItem::Event(envelope) => {
                    if let Some(seq) = envelope.seq {
                        let prev = high_water.load(std::sync::atomic::Ordering::Acquire);
                        if seq <= prev {
                            return None;
                        }
                        high_water.fetch_max(seq, std::sync::atomic::Ordering::AcqRel);
                    }
                    Some(runtime_event_to_sse(envelope.seq, envelope.event))
                }
                BusRecvItem::Lagged { skipped } => {
                    let prev = high_water.load(std::sync::atomic::Ordering::Acquire);
                    let latest_cursor = bus.latest_outbox_seq().max(prev);
                    Some(runtime_event_to_sse(
                        (latest_cursor > 0).then_some(latest_cursor),
                        RuntimeEvent::EventsResyncRequired(EventsResyncRequired {
                            reason: ResyncReason::BroadcastLagged,
                            skipped,
                            latest_cursor,
                        }),
                    ))
                }
            }
        }
    });

    let shutdown_signal = std::sync::Arc::clone(state.lifecycle()).wait_for_shutdown_owned();
    let stream = stream::iter(initial_events)
        .chain(live_stream)
        .chain(stream::pending())
        .take_until(shutdown_signal);
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn runtime_event_to_sse(seq: Option<u64>, event: RuntimeEvent) -> Result<Event, Infallible> {
    let json = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
    let mut sse = Event::default().event("message").data(json);
    if let Some(seq) = seq {
        sse = sse.id(seq.to_string());
    }
    Ok(sse)
}
