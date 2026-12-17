mod auth;
mod error;
mod handlers;
mod state;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ai_engine::{AiProvider, ClaudeCliProvider};
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use axum::Router;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use state::AppState;

/// Bodies larger than this are rejected. Set explicitly because axum's own
/// default is 2 MiB, which silently truncated pasted syllabus and note text
/// long before anything in the app said so.
// Documents arrive base64-encoded inside JSON, which inflates them by about a
// third, so this has to clear document-engine's 15 MB document cap with room to
// spare. Multipart would avoid the inflation but needs a second fetch path in
// api.ts, which hardcodes JSON for every call.
const DEFAULT_MAX_REQUEST_BYTES: usize = 24 * 1024 * 1024;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Reads a tuning knob from the environment, treating unset, empty and
/// unparseable all as "not configured". A typo in an optional knob should warn
/// and fall back, not stop the server from booting — the required secrets
/// (which genuinely must halt startup) are read with `expect` below instead.
fn env_parsed<T: std::str::FromStr>(key: &str) -> Option<T> {
    let raw = std::env::var(key).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.parse::<T>() {
        Ok(value) => Some(value),
        Err(_) => {
            tracing::warn!("ignoring {key}={raw:?} — not a valid value, using the default");
            None
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let db_path = env_or("SQLITE_PATH", "./data/coursemaster.db");
    let pool = academic_core::db::connect(std::path::Path::new(&db_path))
        .await
        .expect("database connects and migrations run");

    let ai_scratch = PathBuf::from(env_or("AI_SCRATCH_DIR", "./data/ai-scratch"));
    std::fs::create_dir_all(&ai_scratch).ok();
    let mut provider = ClaudeCliProvider::new().with_working_dir(ai_scratch);
    if let Ok(model) = std::env::var("CLAUDE_MODEL") {
        provider = provider.with_model(model);
    }
    if let Some(secs) = env_parsed::<u64>("AI_TIMEOUT_SECS") {
        provider = provider.with_timeout_secs(secs);
    }
    if let Some(budget) = env_parsed::<f64>("AI_MAX_BUDGET_USD") {
        provider = provider.with_max_budget_usd(Some(budget));
    }
    if let Some(chars) = env_parsed::<usize>("AI_MAX_INPUT_CHARS") {
        provider = provider.with_max_input_chars(chars);
    }
    let ai: Arc<dyn AiProvider> = Arc::new(provider);

    let state = AppState {
        pool,
        ai,
        jwt_secret: std::env::var("CROSS_APP_JWT_SECRET").expect("CROSS_APP_JWT_SECRET must be set"),
        jwt_issuer: env_or("CROSS_APP_JWT_ISSUER", "iambeep.com"),
        jwt_audience: env_or("CROSS_APP_JWT_AUDIENCE", "coursemaster"),
        owner_email: std::env::var("OWNER_EMAIL").expect("OWNER_EMAIL must be set"),
    };

    let api_routes = Router::new()
        .route("/me", get(handlers::ai::me))
        .route("/ai/status", get(handlers::ai::ai_status))
        .route("/profile", get(handlers::profile::get_profile).put(handlers::profile::save_profile))
        .route("/semesters", get(handlers::courses::list_semesters).post(handlers::courses::create_semester))
        .route("/semesters/{id}", axum::routing::delete(handlers::courses::delete_semester))
        .route("/courses", get(handlers::courses::list_courses).post(handlers::courses::create_course))
        .route(
            "/courses/{id}",
            get(handlers::courses::get_course).delete(handlers::courses::delete_course),
        )
        .route("/courses/{id}/grade", axum::routing::patch(handlers::courses::update_course_grade))
        .route("/courses/{id}/syllabi", get(handlers::syllabus::list_syllabi))
        .route(
            "/assignments",
            get(handlers::assignments::list_assignments).post(handlers::assignments::create_assignment),
        )
        .route(
            "/assignments/{id}",
            axum::routing::patch(handlers::assignments::update_assignment).delete(handlers::assignments::delete_assignment),
        )
        .route("/assignments/{id}/subtasks", get(handlers::assignments::list_subtasks))
        .route("/subtasks", post(handlers::assignments::create_subtask))
        .route("/syllabi", post(handlers::syllabus::submit_syllabus))
        .route("/syllabi/{id}/extractions", get(handlers::syllabus::list_extractions))
        .route("/syllabi/{id}/ask", post(handlers::syllabus::ask_syllabus))
        .route("/extractions/{id}/approve", post(handlers::syllabus::approve_extraction))
        .route("/extractions/{id}/reject", post(handlers::syllabus::reject_extraction))
        .route("/prioritized", get(handlers::scheduler::prioritized_today))
        // Flashcards. Adding any of these means editing ui/src/api.ts's
        // resolveRequest switch too -- the router is only half the contract.
        .route("/decks", get(handlers::decks::list_decks).post(handlers::decks::create_deck))
        .route(
            "/decks/{id}",
            get(handlers::decks::get_deck)
                .patch(handlers::decks::update_deck)
                .delete(handlers::decks::delete_deck),
        )
        .route("/decks/{id}/cards", get(handlers::decks::list_cards).post(handlers::decks::create_card))
        .route(
            "/cards/{id}",
            axum::routing::patch(handlers::decks::update_card).delete(handlers::decks::delete_card),
        )
        .route("/cards/search", get(handlers::decks::search_cards))
        .route(
            "/decks/{id}/imports",
            get(handlers::decks::list_imports).post(handlers::decks::generate_cards),
        )
        .route("/decks/{id}/import-text", post(handlers::decks::import_text))
        .route("/decks/{id}/imports/file", post(handlers::decks::upload_document))
        .route("/decks/{id}/distractors", post(handlers::decks::prepare_distractors))
        .route("/imports/{id}/candidates", get(handlers::decks::list_candidates))
        .route("/imports/{id}/approve-all", post(handlers::decks::approve_all))
        .route("/candidates/{id}/approve", post(handlers::decks::approve_candidate))
        .route("/candidates/{id}/reject", post(handlers::decks::reject_candidate))
        // Spaced repetition. The queue spans every deck and course — that
        // cross-course view is the point, not a per-deck convenience.
        .route("/review/queue", get(handlers::review::due_queue))
        .route("/progress", get(handlers::progress::progress))
        .route("/today", get(handlers::today::today))
        .route("/cards/{id}/review", post(handlers::review::submit_review))
        .route("/cards/{id}/check", post(handlers::review::check_answer))
        .route("/cards/{id}/explain", post(handlers::review::explain))
        .route("/cards/{id}/suspend", post(handlers::review::set_suspended))
        .route("/cards/{id}/schedule", get(handlers::review::card_schedule))
        .route("/cards/{id}/history", get(handlers::review::card_history))
        .route("/calendar-feeds", get(handlers::calendar::list_feeds).post(handlers::calendar::create_feed))
        .route("/calendar-feeds/{id}/sync", post(handlers::calendar::sync_feed))
        .route("/calendar-feeds/{id}/syllabi", get(handlers::calendar::list_feed_batches))
        .route("/calendar-feeds/{id}/detected-courses", get(handlers::calendar::detected_courses))
        .route("/calendar-feeds/link-course", post(handlers::calendar::link_course))
        .route(
            "/courses/{id}/study-guides",
            get(handlers::study::list_study_guides).post(handlers::study::generate_study_guide),
        )
        .route(
            "/courses/{id}/exam-predictions",
            get(handlers::exam_predictor::list_predictions).post(handlers::exam_predictor::generate_prediction),
        )
        .route("/exam-predictions/{id}", axum::routing::delete(handlers::exam_predictor::delete_prediction))
        .route("/study-guides/{id}", get(handlers::study::get_study_guide))
        .route(
            "/courses/{id}/practice-tests",
            get(handlers::study::list_practice_tests).post(handlers::study::generate_practice_test),
        )
        .route("/practice-tests/{id}", get(handlers::study::get_practice_test))
        .route(
            "/practice-tests/{id}/attempts",
            get(handlers::study::list_attempts).post(handlers::study::submit_attempt),
        );

    let allowed_origins: Vec<_> = env_or("WEB_ALLOWED_ORIGINS", "http://localhost:1430")
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_methods(tower_http::cors::Any)
        .allow_headers(tower_http::cors::Any);

    let static_dir = env_or("STATIC_DIR", "../../ui/dist");
    let index_path = format!("{static_dir}/index.html");
    let serve_dir = ServeDir::new(&static_dir).not_found_service(ServeFile::new(index_path));

    // Only the API carries the limit — static assets are served from disk and
    // are not request bodies.
    let max_request_bytes = env_parsed::<usize>("MAX_REQUEST_BYTES").unwrap_or(DEFAULT_MAX_REQUEST_BYTES);
    tracing::info!("max request body: {max_request_bytes} bytes");
    let api_routes = api_routes.layer(DefaultBodyLimit::max(max_request_bytes));

    let app = Router::new()
        .nest("/api", api_routes)
        .fallback_service(serve_dir)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let port: u16 = env_or("PORT", "8080").parse().expect("PORT must be a number");
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("CourseMaster API listening on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind listener");
    axum::serve(listener, app).await.expect("server error");
}
