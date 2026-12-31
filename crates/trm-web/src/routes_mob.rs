//! Allow-listed MOB-S7 HTTP routes: read-only Git status, Cron jobs/runs, Usage limits,
//! and configured Daemon switching.

use axum::{
    Json,
    extract::{Path as RoutePath, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};
use trm_proto::{
    ClientMessage, CronJobId, MAX_CRON_RUNS, ProjectId, ServerMessage, SessionId,
};

use crate::{
    api::{
        AgentUsageDto, ApiErrorBody, CreateCronJobRequest, CronJobDto, CronOverviewDto,
        CronRunDto, GitChangeDto, GitStatusDto, GitSummaryDto, PushSubscribeRequest,
        PushUnsubscribeRequest, RunCronResponse, SelectDaemonRequest, ToggleCronRequest,
        UpdateCronJobRequest, parse_cron_mode,
    },
    push::PushError,
    server::{AppState, map_bridge_error, unexpected_reply},
};

fn query_u64(uri: &Uri, key: &str) -> Result<Option<u64>, &'static str> {
    let Some(raw) = uri.query() else {
        return Ok(None);
    };
    for pair in raw.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
            && !v.is_empty()
        {
            return v
                .parse::<u64>()
                .map(Some)
                .map_err(|_| "invalid numeric query parameter");
        }
    }
    Ok(None)
}

/// Strictly read-only Git summary for a project (or optional session worktree).
pub(crate) async fn get_project_git_status(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    uri: Uri,
) -> Response {
    let session = match query_u64(&uri, "session") {
        Ok(s) => s.map(SessionId),
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    match state
        .hub
        .rpc(&ClientMessage::GitStatus {
            project: ProjectId(id),
            session,
        })
        .await
    {
        Ok(ServerMessage::GitStatus {
            project,
            session,
            branch,
            summary,
            changes,
            truncated,
        }) => Json(GitStatusDto {
            project: project.0,
            session: session.map(|s| s.0),
            branch,
            summary: summary.as_ref().map(GitSummaryDto::from),
            changes: changes.iter().map(GitChangeDto::from).collect(),
            truncated,
        })
        .into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn list_crons(State(state): State<AppState>) -> Response {
    let socket = state.hub.socket_path();
    let jobs = match state.hub.rpc_on(&socket, &ClientMessage::ListCronJobs).await {
        Ok(ServerMessage::CronJobs { jobs }) => jobs.iter().map(CronJobDto::from).collect(),
        Ok(_) => return unexpected_reply(),
        Err(err) => return map_bridge_error(err),
    };
    let timezone = match state.hub.rpc_on(&socket, &ClientMessage::GetTimezone).await {
        Ok(ServerMessage::Timezone { name }) => name,
        Ok(_) => return unexpected_reply(),
        Err(err) => return map_bridge_error(err),
    };
    Json(CronOverviewDto { timezone, jobs }).into_response()
}

pub(crate) async fn create_cron(
    State(state): State<AppState>,
    Json(body): Json<CreateCronJobRequest>,
) -> Response {
    let mode = match parse_cron_mode(&body.mode) {
        Ok(m) => m,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    let command = match body.command.into_proto() {
        Ok(c) => c,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    match state
        .hub
        .rpc(&ClientMessage::CreateCronJob {
            project: body.project.map(ProjectId),
            name: body.name,
            schedule: body.schedule,
            command,
            mode,
        })
        .await
    {
        Ok(ServerMessage::CronJobCreated { job }) => {
            (StatusCode::CREATED, Json(CronJobDto::from(&job))).into_response()
        }
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn update_cron(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    Json(body): Json<UpdateCronJobRequest>,
) -> Response {
    let mode = match parse_cron_mode(&body.mode) {
        Ok(m) => m,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    let command = match body.command.into_proto() {
        Ok(c) => c,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    match state
        .hub
        .rpc(&ClientMessage::UpdateCronJob {
            job: CronJobId(id),
            name: body.name,
            schedule: body.schedule,
            command,
            mode,
        })
        .await
    {
        Ok(ServerMessage::CronJobUpdated { job }) => Json(CronJobDto::from(&job)).into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn toggle_cron(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    Json(body): Json<ToggleCronRequest>,
) -> Response {
    match state
        .hub
        .rpc(&ClientMessage::SetCronEnabled {
            job: CronJobId(id),
            enabled: body.enabled,
        })
        .await
    {
        Ok(ServerMessage::CronJobUpdated { job }) => Json(CronJobDto::from(&job)).into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn run_cron(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
) -> Response {
    match state
        .hub
        .rpc(&ClientMessage::RunCronJob {
            job: CronJobId(id),
        })
        .await
    {
        Ok(ServerMessage::CronJobTriggered { run, .. }) => {
            (StatusCode::CREATED, Json(RunCronResponse { run: run.0 })).into_response()
        }
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn delete_cron(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
) -> Response {
    match state
        .hub
        .rpc(&ClientMessage::DeleteCronJob {
            job: CronJobId(id),
        })
        .await
    {
        Ok(ServerMessage::CronJobDeleted { .. }) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn list_cron_runs(
    State(state): State<AppState>,
    uri: Uri,
) -> Response {
    let job = match query_u64(&uri, "job") {
        Ok(id) => id.map(CronJobId),
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    let limit = match query_u64(&uri, "limit") {
        Ok(Some(n)) => u32::try_from(n).unwrap_or(MAX_CRON_RUNS).clamp(1, MAX_CRON_RUNS),
        Ok(None) => 20.min(MAX_CRON_RUNS),
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    match state
        .hub
        .rpc(&ClientMessage::ListCronRuns { job, limit })
        .await
    {
        Ok(ServerMessage::CronRuns { runs }) => Json(
            runs.iter().map(CronRunDto::from).collect::<Vec<_>>(),
        )
        .into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn get_usage(State(state): State<AppState>) -> Response {
    match state.hub.rpc(&ClientMessage::GetAgentUsage).await {
        Ok(ServerMessage::AgentUsage { usage }) => Json(
            usage.iter().map(AgentUsageDto::from).collect::<Vec<_>>(),
        )
        .into_response(),
        Ok(_) => unexpected_reply(),
        Err(err) => map_bridge_error(err),
    }
}

pub(crate) async fn list_daemons(State(state): State<AppState>) -> Response {
    Json(state.hub.daemons_status()).into_response()
}

pub(crate) async fn select_daemon(
    State(state): State<AppState>,
    Json(body): Json<SelectDaemonRequest>,
) -> Response {
    let id = body.id.trim();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("daemon id is required")),
        )
            .into_response();
    }
    match state.hub.select_daemon(id) {
        Some(list) => Json(list).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(ApiErrorBody::simple("unknown daemon node")),
        )
            .into_response(),
    }
}

pub(crate) async fn get_push_config(State(state): State<AppState>) -> Response {
    Json(state.push.config()).into_response()
}

pub(crate) async fn subscribe_push(
    State(state): State<AppState>,
    Json(body): Json<PushSubscribeRequest>,
) -> Response {
    match state.push.subscribe(body.endpoint, body.p256dh, body.auth) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => map_push_error(err),
    }
}

pub(crate) async fn unsubscribe_push(
    State(state): State<AppState>,
    Json(body): Json<PushUnsubscribeRequest>,
) -> Response {
    match state.push.unsubscribe(&body.endpoint) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => map_push_error(err),
    }
}

fn map_push_error(err: PushError) -> Response {
    match err {
        PushError::Disabled => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiErrorBody::simple("Web Push is unavailable on this server")),
        )
            .into_response(),
        PushError::InvalidEndpoint(_) | PushError::InvalidKey(_) => (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple(err.to_string())),
        )
            .into_response(),
        PushError::TooManySubscriptions => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody::simple(err.to_string())),
        )
            .into_response(),
        PushError::HttpClient(_) | PushError::Io(_) | PushError::Json(_) => {
            eprintln!("trm-web: push state persistence failed: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiErrorBody::simple("could not save push subscription")),
            )
                .into_response()
        }
    }
}
