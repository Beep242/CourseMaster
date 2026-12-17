use academic_core::models::ExamPrediction;
use academic_core::repo::exam_predictions;
use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct GeneratePredictionBody {
    /// The exam or quiz assignment to predict; omitted = a typical exam.
    #[serde(default)]
    pub assignment_id: Option<String>,
    /// Notes, a review sheet, slide text.
    #[serde(default)]
    pub material: Option<String>,
    /// Pasted past exams or quizzes -- the strongest signal for question style.
    #[serde(default)]
    pub past_exams: Option<String>,
}

pub async fn generate_prediction(
    State(state): State<AppState>,
    _user: AuthUser,
    Path(course_id): Path<String>,
    Json(body): Json<GeneratePredictionBody>,
) -> Result<Json<ExamPrediction>, ApiError> {
    let prediction = document_engine::generate_exam_prediction(
        &state.pool,
        state.ai.as_ref(),
        &course_id,
        body.assignment_id.as_deref().filter(|s| !s.is_empty()),
        body.material.as_deref(),
        body.past_exams.as_deref(),
    )
    .await?;
    Ok(Json(prediction))
}

pub async fn list_predictions(
    State(state): State<AppState>,
    _user: AuthUser,
    Path(course_id): Path<String>,
) -> Result<Json<Vec<ExamPrediction>>, ApiError> {
    Ok(Json(exam_predictions::list_by_course(&state.pool, &course_id).await?))
}

pub async fn delete_prediction(State(state): State<AppState>, _user: AuthUser, Path(id): Path<String>) -> Result<Json<()>, ApiError> {
    exam_predictions::delete(&state.pool, &id).await?;
    Ok(Json(()))
}
