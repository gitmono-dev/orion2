use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE};
use axum::response::Response;
use futures_util::{StreamExt, stream};
use orion_contracts::ids::validate_id;
use orion_contracts::sse::{encode_sse_event, parse_resume_cursor};
use orion_contracts::{ErrorEnvelope, SseEvent};
use orion_logs::LogReadQuery;
use tokio_stream::wrappers::BroadcastStream;

use crate::http::{
    ApiError, AppState, authorize_with_policy, error_response, request_error, submit_error,
};

pub(crate) async fn logs(
    State(state): State<AppState>,
    Path(attempt_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let shutdown = state.shutdown().clone();
    tokio::select! {
        _ = shutdown.cancelled() => {
            Err(error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorEnvelope::UNAVAILABLE,
                "service is shutting down",
                "",
            ))
        }
        result = logs_inner(state, attempt_id, headers, query) => result,
    }
}

async fn logs_inner(
    state: AppState,
    attempt_id: String,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Result<Response, ApiError> {
    let (claims, request_id) = authorize_with_policy(
        &state,
        &headers,
        "log.read",
        &orion_contracts::SERVER_HTTP_JWT_POLICY,
    )?;
    validate_id("attempt_id", &attempt_id).map_err(|err| request_error(err, &request_id))?;
    let after = resume_after(&headers, &query, &request_id)?;
    let logs = state.logs().map_err(|err| submit_error(err, &request_id))?;
    let receiver = logs.hub().subscribe(&claims.environment_id, &attempt_id);
    let mut frames = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = after;
    loop {
        let page = logs
            .read_logs(
                &claims.environment_id,
                &attempt_id,
                LogReadQuery {
                    after_sequence: cursor,
                    limit: orion_logs::LOG_READ_LIMIT_DEFAULT,
                },
            )
            .await
            .map_err(|err| submit_error(err, &request_id))?;
        for event in page.events {
            cursor = event_sequence(&event);
            seen.insert(event_key(&event));
            frames.push(encode_sse_event(&event));
        }
        if page.next_cursor.is_none() {
            break;
        }
    }
    let current = state
        .db()
        .get_log_cursor(&claims.environment_id, &attempt_id)
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    let mut end_after_history = false;
    let mut pending_complete = None;
    if current.status == "complete" {
        let sequence = u64::try_from(current.latest_committed_sequence).map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                ErrorEnvelope::INVALID_REQUEST,
                "committed sequence does not fit the log integer range",
                &request_id,
            )
        })?;
        let complete = SseEvent::LogComplete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: claims.environment_id.clone(),
            attempt_id: attempt_id.clone(),
            sequence,
            cursor: sequence.to_string(),
        };
        if seen.insert(event_key(&complete)) {
            pending_complete = Some(complete);
        } else {
            end_after_history = true;
        }
    }
    let history = stream::iter(frames.into_iter().map(Ok::<String, Infallible>));
    let shutdown = state.shutdown().clone();
    let body = if end_after_history {
        Body::from_stream(history.take_until(async move { shutdown.cancelled().await }))
    } else {
        let shutdown = state.shutdown().clone();
        Body::from_stream(
            history
                .chain(live_events_with_shutdown(
                    receiver,
                    seen,
                    after,
                    pending_complete,
                    Some(shutdown.clone()),
                ))
                .take_until(async move { shutdown.cancelled().await }),
        )
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .body(body)
        .expect("valid SSE response"))
}

struct LiveEvents {
    events: BroadcastStream<SseEvent>,
    buffered: BTreeMap<u64, SseEvent>,
    seen: HashSet<(u8, u64)>,
    next_sequence: u64,
    complete: Option<SseEvent>,
    shutdown: Option<crate::Shutdown>,
    finished: bool,
}

#[cfg(test)]
fn live_events(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    seen: HashSet<(u8, u64)>,
    after_sequence: u64,
    complete: Option<SseEvent>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    live_events_with_shutdown(receiver, seen, after_sequence, complete, None)
}

fn live_events_with_shutdown(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    seen: HashSet<(u8, u64)>,
    after_sequence: u64,
    complete: Option<SseEvent>,
    shutdown: Option<crate::Shutdown>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    let next_sequence = seen
        .iter()
        .filter_map(|(kind, sequence)| (*kind == 0).then_some(*sequence))
        .max()
        .unwrap_or(after_sequence)
        .max(after_sequence)
        .saturating_add(1);
    Box::pin(stream::unfold(
        LiveEvents {
            events: BroadcastStream::new(receiver),
            buffered: BTreeMap::new(),
            seen,
            next_sequence,
            complete,
            shutdown,
            finished: false,
        },
        |mut state| async move {
            if state.finished {
                return None;
            }
            loop {
                if let Some(event) = state.buffered.remove(&state.next_sequence) {
                    state.next_sequence = state.next_sequence.saturating_add(1);
                    return Some((Ok(encode_sse_event(&event)), state));
                }
                if state
                    .complete
                    .as_ref()
                    .is_some_and(|event| event_sequence(event) < state.next_sequence)
                {
                    let event = state.complete.take().expect("pending complete");
                    state.finished = true;
                    return Some((Ok(encode_sse_event(&event)), state));
                }
                let next = match &state.shutdown {
                    Some(shutdown) => {
                        tokio::select! {
                            _ = shutdown.cancelled() => return None,
                            event = state.events.next() => event,
                        }
                    }
                    None => state.events.next().await,
                };
                match next {
                    Some(Ok(event @ SseEvent::LogChunk { sequence, .. })) => {
                        if sequence >= state.next_sequence && state.seen.insert(event_key(&event)) {
                            state.buffered.insert(sequence, event);
                        }
                    }
                    Some(Ok(event @ SseEvent::LogComplete { .. })) => {
                        if event_sequence(&event) < state.next_sequence {
                            state.finished = true;
                            return Some((Ok(encode_sse_event(&event)), state));
                        }
                        if state.seen.insert(event_key(&event)) {
                            state.complete = Some(event);
                        }
                    }
                    Some(Err(_)) => {
                        state.finished = true;
                        return Some((
                            Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                            state,
                        ));
                    }
                    None => return None,
                }
            }
        },
    ))
}

fn resume_after(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    request_id: &str,
) -> Result<u64, ApiError> {
    let after = query.get("after").map(String::as_str);
    let last = headers
        .get("last-event-id")
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| {
            request_error(
                ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "illegal SSE resume cursor"),
                request_id,
            )
        })?;
    if let (Some(after), Some(last)) = (after, last)
        && after != last
    {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            ErrorEnvelope::INVALID_REQUEST,
            "after and Last-Event-ID must match",
            request_id,
        ));
    }
    after
        .or(last)
        .map(|value| parse_resume_cursor(value).map_err(|err| request_error(err, request_id)))
        .transpose()
        .map(|value| value.unwrap_or(0))
}

fn event_key(event: &SseEvent) -> (u8, u64) {
    match event {
        SseEvent::LogChunk { sequence, .. } => (0, *sequence),
        SseEvent::LogComplete { sequence, .. } => (1, *sequence),
    }
}

fn event_sequence(event: &SseEvent) -> u64 {
    match event {
        SseEvent::LogChunk { sequence, .. } | SseEvent::LogComplete { sequence, .. } => *sequence,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::convert::Infallible;
    use std::time::Duration;

    use futures_util::{Stream, StreamExt};
    use orion_contracts::SseEvent;

    use super::live_events;

    fn chunk(sequence: u64) -> SseEvent {
        SseEvent::LogChunk {
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: "env01".to_owned(),
            attempt_id: "att01".to_owned(),
            sequence,
            cursor: sequence.to_string(),
            data: sequence.to_string(),
        }
    }

    fn complete(sequence: u64) -> SseEvent {
        SseEvent::LogComplete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: "env01".to_owned(),
            attempt_id: "att01".to_owned(),
            sequence,
            cursor: sequence.to_string(),
        }
    }

    async fn next_frame<S>(events: &mut S) -> String
    where
        S: Stream<Item = Result<String, Infallible>> + Unpin,
    {
        tokio::time::timeout(Duration::from_secs(1), events.next())
            .await
            .expect("frame timed out")
            .expect("stream ended before the expected frame")
            .expect("infallible stream")
    }

    async fn assert_ended<S>(events: &mut S)
    where
        S: Stream<Item = Result<String, Infallible>> + Unpin,
    {
        let end = tokio::time::timeout(Duration::from_secs(1), events.next())
            .await
            .expect("stream did not end");
        assert!(end.is_none());
    }

    #[tokio::test]
    async fn lagged_emits_error_frame_before_ending() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        for sequence in 1..=2 {
            sender.send(chunk(sequence)).expect("publish");
        }
        let mut events = live_events(receiver, HashSet::new(), 0, None);
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn live_complete_emits_final_chunk_before_ending() {
        let (sender, receiver) = tokio::sync::broadcast::channel(2);
        sender.send(chunk(1)).expect("publish");
        sender.send(complete(1)).expect("publish");
        let mut events = live_events(receiver, HashSet::new(), 0, None);
        for expected in [chunk(1), complete(1)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn live_complete_waits_for_all_prior_chunks() {
        let (sender, receiver) = tokio::sync::broadcast::channel(4);
        sender.send(complete(2)).expect("publish complete");
        sender.send(chunk(2)).expect("publish second chunk");
        sender.send(chunk(1)).expect("publish first chunk");
        let mut events = live_events(receiver, HashSet::new(), 0, None);
        for expected in [chunk(1), chunk(2), complete(2)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn finalized_complete_waits_for_queued_chunk() {
        let (sender, receiver) = tokio::sync::broadcast::channel(2);
        sender.send(chunk(2)).expect("publish queued chunk");
        let mut events = live_events(receiver, HashSet::from([(0, 1)]), 0, Some(complete(2)));
        for expected in [chunk(2), complete(2)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn finalized_resume_without_chunks_emits_complete_and_ends() {
        let (_sender, receiver) = tokio::sync::broadcast::channel(1);
        let mut events = live_events(receiver, HashSet::new(), 52, Some(complete(52)));
        assert_eq!(
            next_frame(&mut events).await,
            orion_contracts::encode_sse_event(&complete(52))
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn history_then_live_complete_ends() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        sender.send(complete(1)).expect("publish");
        let history = futures_util::stream::iter(vec![Ok::<_, Infallible>(
            orion_contracts::encode_sse_event(&chunk(1)),
        )]);
        let mut events =
            Box::pin(history.chain(live_events(receiver, HashSet::from([(0, 1)]), 0, None)));
        for expected in [chunk(1), complete(1)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }
}
