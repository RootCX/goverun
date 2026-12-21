use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post};
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::routes::{self, SharedRuntime};

const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

pub async fn serve(runtime: SharedRuntime, port: u16) -> Result<(), std::io::Error> {
    let mut router = Router::new()
        .route("/health", get(routes::health))
        .route("/ready", get(routes::ready))
        .route("/api/v1/status", get(routes::get_status))
        .route("/api/v1/apps", get(routes::list_apps).post(routes::install_app))
        .route("/api/v1/apps/schema/verify", post(routes::verify_schema))
        .route("/api/v1/apps/{app_id}", get(routes::get_app).delete(routes::uninstall_app))
        .route("/api/v1/apps/{app_id}/icon", get(routes::get_icon))
        .route("/api/v1/apps/{app_id}/collections/{entity}", get(routes::list_records).post(routes::create_record))
        .route("/api/v1/apps/{app_id}/collections/{entity}/query", post(routes::query_records))
        .route("/api/v1/federated/{identity_kind}/query", post(routes::federated_query))
        .route("/api/v1/apps/{app_id}/collections/{entity}/bulk", post(routes::bulk_create_records))
        .route(
            "/api/v1/apps/{app_id}/collections/{entity}/{id}",
            get(routes::get_record).patch(routes::update_record).delete(routes::delete_record),
        )
        .route("/api/v1/workers", get(routes::all_worker_statuses))
        .route("/api/v1/apps/{app_id}/worker/start", post(routes::start_worker))
        .route("/api/v1/apps/{app_id}/worker/stop", post(routes::stop_worker))
        .route("/api/v1/apps/{app_id}/worker/status", get(routes::worker_status))
        .route("/api/v1/apps/{app_id}/rpc", post(routes::rpc_proxy))
        .route("/api/v1/apps/{app_id}/secrets", get(routes::list_secrets).post(routes::set_secret))
        .route("/api/v1/apps/{app_id}/secrets/{key_name}", delete(routes::delete_secret))
        .route("/api/v1/llm-models", get(routes::llm_models::list_llm_models).post(routes::llm_models::create_llm_model))
        .route("/api/v1/llm-models/{id}", axum::routing::put(routes::llm_models::update_llm_model).delete(routes::llm_models::delete_llm_model))
        .route("/api/v1/llm-models/{id}/default", axum::routing::put(routes::llm_models::set_default_llm_model))
        .route("/api/v1/platform/secrets", get(routes::list_platform_secrets).post(routes::set_platform_secret))
        .route("/api/v1/platform/secrets/env", get(routes::get_platform_env))
        .route("/api/v1/platform/secrets/{key_name}", delete(routes::delete_platform_secret))
        .route("/api/v1/crons", get(routes::list_all_crons))
        .route("/api/v1/apps/{app_id}/crons", get(routes::list_crons).post(routes::create_cron))
        .route("/api/v1/apps/{app_id}/crons/{id}", axum::routing::patch(routes::update_cron).delete(routes::delete_cron))
        .route("/api/v1/apps/{app_id}/crons/{id}/runs", get(routes::list_cron_runs))
        .route("/api/v1/apps/{app_id}/crons/{id}/trigger", post(routes::trigger_cron))
        .route("/api/v1/apps/{app_id}/webhooks", get(routes::list_webhooks))
        .route("/api/v1/apps/{app_id}/webhooks/{id}/rotate", post(routes::rotate_webhook))
        .route("/api/v1/apps/{app_id}/jobs", get(routes::list_jobs).post(routes::enqueue_job))
        .route("/api/v1/apps/{app_id}/upload", post(routes::upload_file).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)))
        .route(
            "/api/v1/apps/{app_id}/deploy",
            post(routes::deploy_backend).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/v1/db/schemas", get(routes::list_schemas))
        .route("/api/v1/db/schemas/{schema}/tables", get(routes::list_tables))
        .route("/api/v1/db/query", post(routes::execute_query))
        .route("/api/v1/tools", get(crate::tools::routes::list_tools))
        .route("/api/v1/tools/{tool_name}/execute", post(crate::tools::routes::execute_tool));

    if crate::governance::native_executions::enabled() {
        router = router.merge(crate::governance::native_executions::routes());
    }
    // Tenant application code belongs on the separate workload origin. This
    // also excludes bundles and interrupted builds left by earlier installs.
    if !crate::governance::pooled::ingress_enabled() {
        router = router
            .route(
                "/api/v1/apps/{app_id}/frontend",
                post(routes::deploy_frontend).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
            )
            .route(
                "/api/v1/apps/{app_id}/releases",
                get(routes::list_releases).post(routes::deploy_release).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
            )
            .route("/api/v1/apps/{app_id}/releases/rollback", post(routes::rollback_release))
            .route("/apps/{app_id}", get(routes::serve_frontend_root))
            .route("/apps/{app_id}/", get(routes::serve_frontend_root))
            .route("/apps/{app_id}/{*path}", get(routes::serve_frontend))
            .route("/share/{token}", get(routes::serve_share_frontend))
            .merge(crate::builder::routes());
        crate::builder::recover_interrupted(&runtime).await;
    }
    router = router.merge(crate::mcp_server::router(runtime.clone()));

    for ext in runtime.extensions() {
        if let Some(ext_router) = ext.routes() {
            router = router.merge(ext_router);
        }
    }
    router = router.merge(crate::governance::cross_app::routes());
    router = router.merge(crate::governance::publications::routes());
    router = router.merge(crate::governance::publication_reads::routes());
    router = router.merge(crate::governance::approved_actions::routes());
    let auth_config = runtime.auth_config().clone();

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            let o = origin.as_bytes();
            o.starts_with(b"http://localhost:") || o.starts_with(b"http://127.0.0.1:")
                || o.ends_with(b".rootcx.com") || o == b"https://rootcx.com"
        }))
        .allow_methods(tower_http::cors::Any)
        .allow_headers(tower_http::cors::Any);

    let web = crate::governance::web::config()?;
    if web.is_some() {
        router = router.route("/api/v1/apps/{app}/web-session", post(crate::governance::web::launch));
    }
    if crate::governance::pooled::ingress_enabled() {
        if std::env::var("GOVERUN_DELIVERY").as_deref() == Ok("1") {
            if std::env::var("GOVERUN_BUILDS").is_ok() {
                router = router
                    .route("/api/v1/build-worker/claim", post(routes::builds::claim))
                    .route("/api/v1/build-worker/{id}/publication", post(routes::builds::publication).layer(DefaultBodyLimit::max(1024)))
                    .route("/api/v1/build-worker/{id}", post(routes::builds::finish).layer(DefaultBodyLimit::max(1024)))
                    .route("/api/v1/apps/{app_id}/deployments/builds/{id}",
                    get(routes::builds::status).post(routes::builds::submit));
            }
            router = router
                .route("/api/v1/apps/{app_id}/deployments", post(routes::delivery::request).layer(DefaultBodyLimit::max(256*1024)))
                .route("/api/v1/apps/{app_id}/deployments/{id}/review", get(routes::delivery::review).post(routes::delivery::decide).layer(DefaultBodyLimit::max(1024)))
                .route("/api/v1/apps/{app_id}/deployments/{id}/authorize", post(routes::delivery::authorize_release).layer(DefaultBodyLimit::max(1024)))
                .route("/api/v1/apps/{app_id}/deployments/{id}/apply", post(routes::delivery::apply).layer(DefaultBodyLimit::max(1024)))
                .route("/api/v1/apps/{app_id}/deployments/{id}/import", get(routes::delivery::import_plan).post(routes::delivery::import_rows).layer(DefaultBodyLimit::max(1024*1024)))
                .route("/api/v1/apps/{app_id}/deployments/{id}", get(routes::delivery::status));
        } else if std::env::var("GOVERUN_LOCAL_IMPORT").as_deref()==Ok("1") {
            router=router.route("/api/v1/apps/{app_id}/development-schema",post(routes::delivery::development).layer(DefaultBodyLimit::max(256*1024)));
        }
        if std::env::var("GOVERUN_DELIVERY").as_deref() == Ok("1")
            || std::env::var("GOVERUN_LOCAL_IMPORT").as_deref() == Ok("1") {
            router = routes::governance::register(router);
        }
        router = routes::accounts::register(router);
        router = routes::console::register(router).layer(axum::middleware::from_fn_with_state(
            runtime.clone(), crate::governance::request_audit::observe));
    }
    let direct = runtime.clone();
    let router = router
        .layer(axum::Extension(auth_config))
        .layer(cors)
        .with_state(runtime);
    let bind = if std::env::var("ROOTCX_BIND").is_ok() { "0.0.0.0" } else { "127.0.0.1" };
    let bind = std::env::var("GOVERUN_CONTROL_BIND").unwrap_or_else(|_| bind.to_owned());
    let listener = tokio::net::TcpListener::bind((bind.as_str(),port)).await?;
    let public = crate::governance::web::serve(direct.clone(), web);
    tracing::info!(port = port, bind = bind, "runtime HTTP server listening");
    if crate::governance::direct::enabled() {
        tokio::select! {
            result = public => result,
            result = crate::governance::direct::serve(direct) => result,
            result = axum::serve(listener, router) => result,
        }
    } else {
        tokio::select! {
            result = public => result,
            result = axum::serve(listener, router) => result,
        }
    }
}
