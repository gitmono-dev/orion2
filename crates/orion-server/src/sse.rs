use std::collections::{BTreeMap, HashMap};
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
    let (claims, request_id) =
        authorize_with_policy(&state, &headers, "log.read", state.http_jwt_policy())?;
    validate_id("attempt_id", &attempt_id).map_err(|err| request_error(err, &request_id))?;
    let after = resume_after(&headers, &query, &request_id)?;
    let receiver = state
        .logs()
        .map_err(|err| submit_error(err, &request_id))?
        .hub()
        .subscribe(&claims.environment_id, &attempt_id);
    let history_state = state.clone();
    let environment_id = claims.environment_id.clone();
    let history_attempt_id = attempt_id.clone();
    let read_page = move |cursor| {
        let state = history_state.clone();
        let environment_id = environment_id.clone();
        let attempt_id = history_attempt_id.clone();
        async move {
            let logs = state.logs()?;
            logs.read_logs(
                &environment_id,
                &attempt_id,
                LogReadQuery {
                    after_sequence: cursor,
                    limit: orion_logs::LOG_READ_LIMIT_MAX,
                },
            )
            .await
        }
    };
    let first_page = read_page(after)
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    let next_cursor = first_page
        .next_cursor
        .as_deref()
        .map(parse_resume_cursor)
        .transpose()
        .map_err(|err| request_error(err, &request_id))?;
    let chunk_high_watermark = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(after));
    let history = history_events(
        read_page,
        first_page.events,
        next_cursor,
        chunk_high_watermark.clone(),
    );
    let current = state
        .db()
        .get_log_cursor(&claims.environment_id, &attempt_id)
        .await
        .map_err(|err| submit_error(err, &request_id))?;
    let pending_complete = if current.status == "complete" {
        let sequence = u64::try_from(current.latest_committed_sequence).map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                ErrorEnvelope::INVALID_REQUEST,
                "committed sequence does not fit the log integer range",
                &request_id,
            )
        })?;
        Some(SseEvent::LogComplete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: claims.environment_id.clone(),
            attempt_id: attempt_id.clone(),
            sequence,
            cursor: sequence.to_string(),
        })
    } else {
        None
    };
    let shutdown = state.shutdown().clone();
    let writer_shutdown = shutdown.clone();
    let live = stream::once(async move {
        live_events_with_shutdown(
            receiver,
            after,
            chunk_high_watermark.load(std::sync::atomic::Ordering::Relaxed),
            pending_complete,
            Some(shutdown.clone()),
        )
    })
    .flatten();
    let EventWriter { body, task } = event_writer(history.chain(live), writer_shutdown);
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .body(body)
        .expect("valid SSE response");
    response.extensions_mut().insert(std::sync::Arc::new(task));
    Ok(response)
}

struct EventWriter {
    body: Body,
    task: tokio::task::JoinHandle<()>,
}

fn event_writer<S>(events: S, shutdown: crate::Shutdown) -> EventWriter
where
    S: futures_util::Stream<Item = Result<String, Infallible>> + Send + 'static,
{
    let (sender, receiver) = tokio::sync::mpsc::channel(orion_logs::HUB_CAPACITY);
    let task = tokio::spawn(async move {
        let mut events = Box::pin(events);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = sender.closed() => break,
                event = events.next() => {
                    match event {
                        Some(event) => {
                            tokio::select! {
                                _ = shutdown.cancelled() => break,
                                result = sender.send(event) => {
                                    if result.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        None => break,
                    }
                }
            }
        }
    });
    EventWriter {
        body: Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver)),
        task,
    }
}

struct History<F> {
    read_page: F,
    page: std::collections::VecDeque<SseEvent>,
    next_cursor: Option<u64>,
    chunk_high_watermark: std::sync::Arc<std::sync::atomic::AtomicU64>,
    finished: bool,
}

fn history_events<F, Fut>(
    read_page: F,
    events: Vec<SseEvent>,
    next_cursor: Option<u64>,
    chunk_high_watermark: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>>
where
    F: FnMut(u64) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<orion_logs::LogPage, orion_contracts::ErrorEnvelope>>
        + Send
        + 'static,
{
    stream::unfold(
        History {
            read_page,
            page: events.into(),
            next_cursor,
            chunk_high_watermark,
            finished: false,
        },
        |mut state| async move {
            if state.finished {
                return None;
            }
            loop {
                if let Some(event) = state.page.pop_front() {
                    state
                        .chunk_high_watermark
                        .store(event_sequence(&event), std::sync::atomic::Ordering::Relaxed);
                    return Some((Ok(encode_sse_event(&event)), state));
                }
                let cursor = state.next_cursor?;
                match (state.read_page)(cursor).await {
                    Ok(page) => {
                        let next_cursor = page
                            .next_cursor
                            .as_deref()
                            .map(parse_resume_cursor)
                            .transpose();
                        let Ok(next_cursor) = next_cursor else {
                            state.finished = true;
                            return Some((
                                Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                                state,
                            ));
                        };
                        state.next_cursor = next_cursor;
                        if page.events.is_empty() && next_cursor.is_some() {
                            state.finished = true;
                            return Some((
                                Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                                state,
                            ));
                        }
                        state.page = page.events.into();
                    }
                    Err(_) => {
                        state.finished = true;
                        return Some((
                            Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                            state,
                        ));
                    }
                }
            }
        },
    )
}

const SSE_KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
const SSE_GAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

struct LiveEvents {
    events: BroadcastStream<SseEvent>,
    buffered: BTreeMap<u64, SseEvent>,
    chunk_high_watermark: u64,
    complete_watermark: Option<SseEvent>,
    gap_deadline: Option<tokio::time::Instant>,
    gap_timeout: std::time::Duration,
    keepalive: tokio::time::Interval,
    shutdown: Option<crate::Shutdown>,
    finished: bool,
}

#[cfg(test)]
fn live_events(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    after_sequence: u64,
    chunk_high_watermark: u64,
    complete: Option<SseEvent>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    live_events_with_shutdown(
        receiver,
        after_sequence,
        chunk_high_watermark,
        complete,
        None,
    )
}

#[cfg(test)]
fn live_events_with_timing(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    after_sequence: u64,
    chunk_high_watermark: u64,
    complete: Option<SseEvent>,
    keepalive_interval: std::time::Duration,
    gap_timeout: std::time::Duration,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    live_events_with_shutdown_and_timing(
        receiver,
        after_sequence,
        chunk_high_watermark,
        complete,
        None,
        keepalive_interval,
        gap_timeout,
    )
}

fn live_events_with_shutdown(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    after_sequence: u64,
    chunk_high_watermark: u64,
    complete: Option<SseEvent>,
    shutdown: Option<crate::Shutdown>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    live_events_with_shutdown_and_timing(
        receiver,
        after_sequence,
        chunk_high_watermark,
        complete,
        shutdown,
        SSE_KEEPALIVE_INTERVAL,
        SSE_GAP_TIMEOUT,
    )
}

fn live_events_with_shutdown_and_timing(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    after_sequence: u64,
    chunk_high_watermark: u64,
    complete: Option<SseEvent>,
    shutdown: Option<crate::Shutdown>,
    keepalive_interval: std::time::Duration,
    gap_timeout: std::time::Duration,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    let mut keepalive = tokio::time::interval(keepalive_interval);
    keepalive.reset();
    Box::pin(stream::unfold(
        LiveEvents {
            events: BroadcastStream::new(receiver),
            buffered: BTreeMap::new(),
            chunk_high_watermark: chunk_high_watermark.max(after_sequence),
            complete_watermark: complete,
            gap_deadline: None,
            gap_timeout,
            keepalive,
            shutdown,
            finished: false,
        },
        |mut state| async move {
            if state.finished {
                return None;
            }
            loop {
                let next_sequence = state.chunk_high_watermark.saturating_add(1);
                let has_gap = state
                    .buffered
                    .keys()
                    .any(|sequence| *sequence > next_sequence)
                    || state
                        .complete_watermark
                        .as_ref()
                        .is_some_and(|event| event_sequence(event) >= next_sequence);
                match (has_gap, state.gap_deadline) {
                    (true, None) => {
                        state.gap_deadline = Some(tokio::time::Instant::now() + state.gap_timeout);
                    }
                    (false, _) => state.gap_deadline = None,
                    _ => {}
                }
                if let Some(event) = state.buffered.remove(&next_sequence) {
                    state.chunk_high_watermark = next_sequence;
                    return Some((Ok(encode_sse_event(&event)), state));
                }
                if state
                    .complete_watermark
                    .as_ref()
                    .is_some_and(|event| event_sequence(event) < next_sequence)
                {
                    let event = state.complete_watermark.take().expect("pending complete");
                    state.finished = true;
                    return Some((Ok(encode_sse_event(&event)), state));
                }
                let gap_deadline = state.gap_deadline;
                let shutdown = state.shutdown.clone();
                let next = match shutdown {
                    Some(shutdown) => {
                        tokio::select! {
                            _ = shutdown.cancelled() => return None,
                            _ = state.keepalive.tick() => {
                                return Some((Ok(": keepalive\n\n".to_owned()), state));
                            }
                            _ = gap_expired(gap_deadline) => {
                                state.finished = true;
                                return Some((
                                    Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                                    state,
                                ));
                            }
                            event = state.events.next() => event,
                        }
                    }
                    None => {
                        tokio::select! {
                            _ = state.keepalive.tick() => {
                                return Some((Ok(": keepalive\n\n".to_owned()), state));
                            }
                            _ = gap_expired(gap_deadline) => {
                                state.finished = true;
                                return Some((
                                    Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                                    state,
                                ));
                            }
                            event = state.events.next() => event,
                        }
                    }
                };
                match next {
                    Some(Ok(event @ SseEvent::LogChunk { sequence, .. })) => {
                        if sequence >= next_sequence && !state.buffered.contains_key(&sequence) {
                            if state.buffered.len() >= orion_logs::HUB_CAPACITY {
                                state.finished = true;
                                return Some((
                                    Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()),
                                    state,
                                ));
                            }
                            state.buffered.insert(sequence, event);
                        }
                    }
                    Some(Ok(event @ SseEvent::LogComplete { .. })) => {
                        if event_sequence(&event) < next_sequence {
                            state.finished = true;
                            return Some((Ok(encode_sse_event(&event)), state));
                        }
                        if state.complete_watermark.as_ref().map(event_sequence)
                            != Some(event_sequence(&event))
                        {
                            state.complete_watermark = Some(event);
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

async fn gap_expired(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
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

fn event_sequence(event: &SseEvent) -> u64 {
    match event {
        SseEvent::LogChunk { sequence, .. } | SseEvent::LogComplete { sequence, .. } => *sequence,
    }
}

#[cfg(test)]
mod tests {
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
        let mut events = live_events(receiver, 0, 0, None);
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
        let mut events = live_events(receiver, 0, 0, None);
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
        let mut events = live_events(receiver, 0, 0, None);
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
        let mut events = live_events(receiver, 0, 1, Some(complete(2)));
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
        let mut events = live_events(receiver, 52, 52, Some(complete(52)));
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
        let mut events = Box::pin(history.chain(live_events(receiver, 0, 1, None)));
        for expected in [chunk(1), complete(1)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }

    fn prd25_reader(
        calls: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    ) -> impl FnMut(u64) -> std::future::Ready<Result<orion_logs::LogPage, orion_contracts::ErrorEnvelope>>
    {
        move |cursor| {
            calls.lock().expect("page call log").push(cursor);
            let end = (cursor + 100).min(205);
            let events = (cursor + 1..=end).map(chunk).collect();
            std::future::ready(Ok(orion_logs::LogPage {
                events,
                next_cursor: (end < 205).then_some(end.to_string()),
                committed: 205,
            }))
        }
    }

    #[tokio::test]
    async fn prd25_history_pages_are_lazy_and_bounded() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut reader = prd25_reader(calls.clone());
        let first = reader(0).await.expect("first page");
        let next_cursor = first
            .next_cursor
            .as_deref()
            .map(orion_contracts::sse::parse_resume_cursor)
            .transpose()
            .expect("first cursor");
        let watermark = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut events = Box::pin(super::history_events(
            reader,
            first.events,
            next_cursor,
            watermark.clone(),
        ));
        for expected in 1..=100 {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&chunk(expected))
            );
        }
        assert_eq!(calls.lock().expect("page call log").as_slice(), &[0]);
        for expected in 101..=200 {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&chunk(expected))
            );
        }
        assert_eq!(calls.lock().expect("page call log").as_slice(), &[0, 100]);
        for expected in 201..=205 {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&chunk(expected))
            );
        }
        assert_eq!(
            calls.lock().expect("page call log").as_slice(),
            &[0, 100, 200]
        );
        assert_ended(&mut events).await;
        assert_eq!(watermark.load(std::sync::atomic::Ordering::Relaxed), 205);
    }

    #[tokio::test]
    async fn prd25_history_resume_preserves_sequence_and_cursor() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut reader = prd25_reader(calls.clone());
        let first = reader(100).await.expect("resume page");
        let next_cursor = first
            .next_cursor
            .as_deref()
            .map(orion_contracts::sse::parse_resume_cursor)
            .transpose()
            .expect("resume cursor");
        let watermark = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(100));
        let mut events = Box::pin(super::history_events(
            reader,
            first.events,
            next_cursor,
            watermark.clone(),
        ));
        for expected in 101..=205 {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&chunk(expected))
            );
        }
        assert_eq!(calls.lock().expect("page call log").as_slice(), &[100, 200]);
        assert_ended(&mut events).await;
        assert_eq!(watermark.load(std::sync::atomic::Ordering::Relaxed), 205);
    }

    #[tokio::test]
    async fn prd08_live_reorders_within_capacity() {
        let (sender, receiver) = tokio::sync::broadcast::channel(4);
        sender.send(complete(3)).expect("publish complete");
        sender.send(chunk(3)).expect("publish third chunk");
        sender.send(chunk(1)).expect("publish first chunk");
        sender.send(chunk(2)).expect("publish second chunk");
        let mut events = live_events(receiver, 0, 0, None);
        for expected in [chunk(1), chunk(2), chunk(3), complete(3)] {
            assert_eq!(
                next_frame(&mut events).await,
                orion_contracts::encode_sse_event(&expected)
            );
        }
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd08_live_buffer_is_capped() {
        let (sender, receiver) = tokio::sync::broadcast::channel(512);
        sender.send(chunk(257)).expect("publish out-of-order chunk");
        for sequence in 2..=258 {
            sender
                .send(chunk(sequence))
                .expect("publish buffered chunk");
        }
        let mut events = live_events(receiver, 0, 0, None);
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd08_gap_timeout_closes_stream() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        sender.send(chunk(2)).expect("publish gapped chunk");
        let mut events = super::live_events_with_timing(
            receiver,
            0,
            0,
            None,
            Duration::from_secs(3600),
            Duration::from_millis(20),
        );
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd08_keepalive_does_not_change_cursor() {
        let (sender, receiver) = tokio::sync::broadcast::channel(2);
        let mut events = super::live_events_with_timing(
            receiver,
            0,
            0,
            None,
            Duration::from_millis(20),
            Duration::from_secs(3600),
        );
        assert_eq!(next_frame(&mut events).await, ": keepalive\n\n");
        sender.send(chunk(1)).expect("publish after keepalive");
        assert_eq!(
            next_frame(&mut events).await,
            orion_contracts::encode_sse_event(&chunk(1))
        );
        sender.send(complete(1)).expect("publish complete");
        assert_eq!(
            next_frame(&mut events).await,
            orion_contracts::encode_sse_event(&complete(1))
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd55_gap_timeout_stops_after_unavailable() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        sender.send(chunk(2)).expect("publish gapped chunk");
        let mut events = super::live_events_with_timing(
            receiver,
            0,
            0,
            None,
            Duration::from_secs(3600),
            Duration::from_millis(20),
        );
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd55_full_buffer_stops_after_unavailable() {
        let (sender, receiver) = tokio::sync::broadcast::channel(512);
        sender.send(chunk(257)).expect("publish out-of-order chunk");
        for sequence in 2..=258 {
            sender
                .send(chunk(sequence))
                .expect("publish buffered chunk");
        }
        let mut events = live_events(receiver, 0, 0, None);
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd55_lagged_stops_after_unavailable() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        for sequence in 1..=2 {
            sender.send(chunk(sequence)).expect("publish");
        }
        let mut events = live_events(receiver, 0, 0, None);
        assert_eq!(
            next_frame(&mut events).await,
            "data: {\"code\":\"unavailable\"}\n\n"
        );
        assert_ended(&mut events).await;
    }

    #[tokio::test]
    async fn prd55_disconnect_releases_writer() {
        let shutdown = crate::Shutdown::new(Duration::from_secs(10));
        let super::EventWriter { body, task } = super::event_writer(
            futures_util::stream::pending::<Result<String, Infallible>>(),
            shutdown,
        );
        drop(body);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("writer did not stop after client disconnect")
            .expect("writer task");
    }

    #[tokio::test]
    async fn prd55_slow_client_releases_writer_and_stays_bounded() {
        let shutdown = crate::Shutdown::new(Duration::from_secs(10));
        let events = futures_util::stream::iter(
            (1..=1000).map(|sequence| Ok::<String, Infallible>(sequence.to_string())),
        );
        let super::EventWriter { body, task } = super::event_writer(events, shutdown);
        drop(body);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("writer did not stop after slow client disconnect")
            .expect("writer task");
    }
}
