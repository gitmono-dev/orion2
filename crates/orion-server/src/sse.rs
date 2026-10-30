use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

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
            frames.push(encode_sse_event(&complete));
        }
    }
    let live = live_events(receiver, seen);
    let stream = stream::iter(frames.into_iter().map(Ok::<String, Infallible>)).chain(live);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .expect("valid SSE response"))
}

fn live_events(
    receiver: tokio::sync::broadcast::Receiver<SseEvent>,
    mut seen: HashSet<(u8, u64)>,
) -> impl futures_util::Stream<Item = Result<String, Infallible>> {
    let events =
        tokio_stream::StreamExt::filter_map(BroadcastStream::new(receiver), move |result| {
            match result {
                Ok(event) if seen.insert(event_key(&event)) => Some(Ok(event)),
                Ok(_) => None,
                Err(err) => Some(Err(err)),
            }
        });
    let failed = Arc::new(AtomicBool::new(false));
    let stop = failed.clone();
    let mapped = futures_util::StreamExt::map(events, move |result| match result {
        Ok(event) => Ok::<String, Infallible>(encode_sse_event(&event)),
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned())
        }
    });
    futures_util::StreamExt::take_until(
        mapped,
        futures_util::future::poll_fn(move |_: &mut Context<'_>| {
            if failed.load(Ordering::Relaxed) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    )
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

    use futures_util::StreamExt;
    use orion_contracts::SseEvent;

    use super::live_events;

    #[tokio::test]
    async fn lagged_emits_error_frame_before_ending() {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        for sequence in 1..=2 {
            sender
                .send(SseEvent::LogChunk {
                    namespace: "orion.v1".to_owned(),
                    version: 1,
                    environment_id: "env01".to_owned(),
                    attempt_id: "att01".to_owned(),
                    sequence,
                    cursor: sequence.to_string(),
                    data: sequence.to_string(),
                })
                .expect("publish");
        }
        let mut events = live_events(receiver, HashSet::new());
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
            .await
            .expect("first frame timed out");
        assert_eq!(
            first,
            Some(Ok("data: {\"code\":\"unavailable\"}\n\n".to_owned()))
        );
        let second = tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
            .await
            .expect("stream did not end");
        assert!(second.is_none());
    }
}
