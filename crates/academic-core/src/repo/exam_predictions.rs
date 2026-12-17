use std::collections::HashMap;

use sqlx::{Row, SqlitePool};

use super::new_id;
use crate::error::CoreError;
use crate::models::{ExamPrediction, WeakTopic};

const COLUMNS: &str = "id, course_id, assignment_id, title, result_json, created_at";

fn row_to_prediction(r: sqlx::sqlite::SqliteRow) -> Result<ExamPrediction, CoreError> {
    let raw: String = r.try_get("result_json")?;
    Ok(ExamPrediction {
        id: r.try_get("id")?,
        course_id: r.try_get("course_id")?,
        assignment_id: r.try_get("assignment_id")?,
        title: r.try_get("title")?,
        // A row we can't parse degrades to null rather than failing the whole
        // list -- the UI shows it as an empty prediction instead of a 500.
        result: serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null),
        created_at: r.try_get("created_at")?,
    })
}

pub async fn create(
    pool: &SqlitePool,
    course_id: &str,
    assignment_id: Option<&str>,
    title: &str,
    result: &serde_json::Value,
) -> Result<ExamPrediction, CoreError> {
    let id = new_id();
    sqlx::query("INSERT INTO exam_predictions (id, course_id, assignment_id, title, result_json) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(course_id)
        .bind(assignment_id)
        .bind(title)
        .bind(result.to_string())
        .execute(pool)
        .await?;
    get(pool, &id).await?.ok_or_else(|| CoreError::NotFound(id))
}

pub async fn get(pool: &SqlitePool, id: &str) -> Result<Option<ExamPrediction>, CoreError> {
    let row = sqlx::query(&format!("SELECT {COLUMNS} FROM exam_predictions WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    row.map(row_to_prediction).transpose()
}

pub async fn list_by_course(pool: &SqlitePool, course_id: &str) -> Result<Vec<ExamPrediction>, CoreError> {
    let rows = sqlx::query(&format!("SELECT {COLUMNS} FROM exam_predictions WHERE course_id = ? ORDER BY created_at DESC"))
        .bind(course_id)
        .fetch_all(pool)
        .await?;
    rows.into_iter().map(row_to_prediction).collect()
}

pub async fn delete(pool: &SqlitePool, id: &str) -> Result<(), CoreError> {
    sqlx::query("DELETE FROM exam_predictions WHERE id = ?").bind(id).execute(pool).await?;
    Ok(())
}

/// Topics this course's recent practice attempts got wrong, worst first.
pub async fn weak_topics(pool: &SqlitePool, course_id: &str, limit: usize) -> Result<Vec<WeakTopic>, CoreError> {
    let rows = sqlx::query(
        "SELECT a.answers_json FROM practice_attempts a
         JOIN practice_tests t ON t.id = a.practice_test_id
         WHERE t.course_id = ?
         ORDER BY a.completed_at DESC LIMIT 20",
    )
    .bind(course_id)
    .fetch_all(pool)
    .await?;
    let attempts: Vec<serde_json::Value> = rows
        .into_iter()
        .filter_map(|r| r.try_get::<String, _>("answers_json").ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    Ok(aggregate_weak_topics(&attempts, limit))
}

/// Pure so it can be tested without a database. Each attempt's `answers_json`
/// is an array of graded answers carrying `topic` and `is_correct`.
pub fn aggregate_weak_topics(attempts: &[serde_json::Value], limit: usize) -> Vec<WeakTopic> {
    let mut counts: HashMap<String, (u32, u32)> = HashMap::new();
    for attempt in attempts {
        let Some(answers) = attempt.as_array() else { continue };
        for answer in answers {
            let Some(topic) = answer.get("topic").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()) else {
                continue;
            };
            let entry = counts.entry(topic.to_string()).or_insert((0, 0));
            entry.1 += 1;
            if answer.get("is_correct").and_then(|c| c.as_bool()) != Some(true) {
                entry.0 += 1;
            }
        }
    }
    let mut weak: Vec<WeakTopic> = counts
        .into_iter()
        .filter(|(_, (wrong, _))| *wrong > 0)
        .map(|(topic, (wrong, total))| WeakTopic { topic, wrong, total })
        .collect();
    // Most misses first; ties by the worse hit rate, then name for a stable order.
    weak.sort_by(|a, b| {
        b.wrong
            .cmp(&a.wrong)
            .then_with(|| (b.wrong * a.total).cmp(&(a.wrong * b.total)))
            .then_with(|| a.topic.cmp(&b.topic))
    });
    weak.truncate(limit);
    weak
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ranks_by_misses_and_ignores_clean_topics() {
        let attempts = vec![
            json!([
                {"topic": "Ohm's law", "is_correct": false},
                {"topic": "Ohm's law", "is_correct": true},
                {"topic": "Kirchhoff", "is_correct": false},
                {"topic": "Kirchhoff", "is_correct": false},
                {"topic": "Power", "is_correct": true},
            ]),
            json!("not an array"),
        ];
        let weak = aggregate_weak_topics(&attempts, 5);
        assert_eq!(weak.len(), 2);
        assert_eq!(weak[0], WeakTopic { topic: "Kirchhoff".into(), wrong: 2, total: 2 });
        assert_eq!(weak[1].topic, "Ohm's law");
    }

    #[test]
    fn limit_and_blank_topics() {
        let attempts = vec![json!([
            {"topic": "  ", "is_correct": false},
            {"topic": "A", "is_correct": false},
            {"topic": "B", "is_correct": false},
        ])];
        assert_eq!(aggregate_weak_topics(&attempts, 1).len(), 1);
    }
}
