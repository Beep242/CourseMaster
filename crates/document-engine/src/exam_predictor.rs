//! Exam predictor: ranks the topics and questions most likely to appear on an
//! upcoming exam, from what the student actually has -- the syllabus, notes or
//! a review sheet, past exams -- plus where they've been losing practice points.
//!
//! A prediction is an inference, not knowledge of the exam. The prompt forces
//! every topic to name its `basis` (where the signal came from) so the UI can
//! show *why*, and `general_knowledge` is an explicit, visibly weaker basis.
//! Confidence is capped by what was supplied: with only a syllabus the model is
//! told it may not claim high confidence, and `normalize` enforces the cap.

use academic_core::models::{Assignment, AssignmentKind, ExamPrediction, WeakTopic};
use academic_core::repo::{assignments, courses, exam_predictions, syllabus};
use academic_core::{CoreError, SqlitePool};
use ai_engine::{AiProvider, ExtractionRequest};
use serde_json::{json, Value};

use crate::error::DocumentError;

const MAX_SYLLABUS_CHARS: usize = 20_000;
const MAX_MATERIAL_CHARS: usize = 60_000;
const MAX_TOPICS: usize = 12;
const MAX_QUESTIONS: usize = 12;

const SYSTEM_PROMPT: &str = "You are an experienced college teaching assistant who has written and graded many \
exams for courses like this one. Predict what will most likely appear on the student's upcoming exam.\n\
Rules:\n\
- Base predictions on the material provided: the syllabus (stated exam coverage, weekly topics, weighting), \
the student's notes or review sheet (what the instructor emphasised or repeated), and past exams (question \
style, format, recurring topics). A topic the instructor stressed, listed as covered, or that recurs across \
past exams should rank higher.\n\
- Every topic needs a `basis`: syllabus, past_exam, notes, or general_knowledge. Use general_knowledge only \
when nothing provided supports it, and then keep its likelihood modest.\n\
- `evidence` must be short pointers to the provided material (e.g. 'syllabus: Week 6 lists Kirchhoff's laws', \
'past exam Q3 tested this'). Never invent a quote, a date, a grade weight or a policy that was not provided.\n\
- Likelihood is an integer 0-100 for 'this topic is tested'. Do not give most topics 90+; spread them honestly.\n\
- Predicted questions must be original, in the style and format the past exams or syllabus suggest, each with a \
correct model answer. They are practice, not a leak -- never claim to know the real questions.\n\
- Be honest about uncertainty. With only a syllabus, confidence is at most 'medium'. With no past exams and no \
notes, say so in confidence_note. If a student weak-topics list is given, use it only to tailor study_tip, \
not to inflate likelihood.";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "summary": { "type": "string", "description": "2-3 sentences: what the exam most likely emphasises and format expectations" },
            "confidence": { "type": "string", "enum": ["low", "medium", "high"] },
            "confidence_note": { "type": "string", "description": "one sentence on what would make this prediction more reliable" },
            "topics": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string" },
                        "likelihood": { "type": "integer", "minimum": 0, "maximum": 100 },
                        "basis": { "type": "string", "enum": ["syllabus", "past_exam", "notes", "general_knowledge"] },
                        "reasoning": { "type": "string" },
                        "evidence": { "type": "array", "items": { "type": "string" } },
                        "study_tip": { "type": "string" }
                    },
                    "required": ["topic", "likelihood", "basis", "reasoning", "evidence", "study_tip"]
                }
            },
            "questions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["multiple_choice", "true_false", "short_answer", "problem"] },
                        "topic": { "type": "string" },
                        "question_text": { "type": "string" },
                        "likelihood": { "type": "string", "enum": ["high", "medium", "low"] },
                        "why": { "type": "string" },
                        "model_answer": { "type": "string" }
                    },
                    "required": ["kind", "topic", "question_text", "likelihood", "why", "model_answer"]
                }
            }
        },
        "required": ["summary", "confidence", "confidence_note", "topics", "questions"]
    })
}

fn clip(s: &str, max: usize) -> String {
    // chars(), not byte slicing: `&s[..max]` panics mid-character (see CLAUDE.md on `truncate`).
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("\n[…truncated]");
        out
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

/// Turns the model's output into the stored shape: drops unusable entries,
/// clamps likelihood, orders topics most-likely first and caps list sizes.
/// Returns `None` when nothing usable survived.
pub(crate) fn normalize(raw: &Value, has_past_exams: bool, has_notes: bool) -> Option<Value> {
    let mut topics: Vec<Value> = raw
        .get("topics")
        .and_then(|t| t.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|t| {
                    let topic = str_field(t, "topic");
                    if topic.is_empty() {
                        return None;
                    }
                    let likelihood = t.get("likelihood").and_then(|l| l.as_f64()).unwrap_or(0.0).round().clamp(0.0, 100.0) as i64;
                    let basis = match str_field(t, "basis").as_str() {
                        b @ ("syllabus" | "past_exam" | "notes") => b.to_string(),
                        _ => "general_knowledge".to_string(),
                    };
                    let evidence: Vec<String> = t
                        .get("evidence")
                        .and_then(|e| e.as_array())
                        .map(|a| a.iter().filter_map(|e| e.as_str()).map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect())
                        .unwrap_or_default();
                    Some(json!({
                        "topic": topic,
                        "likelihood": likelihood,
                        "basis": basis,
                        "reasoning": str_field(t, "reasoning"),
                        "evidence": evidence,
                        "study_tip": str_field(t, "study_tip"),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    topics.sort_by_key(|t| std::cmp::Reverse(t["likelihood"].as_i64().unwrap_or(0)));
    topics.truncate(MAX_TOPICS);

    let mut questions: Vec<Value> = raw
        .get("questions")
        .and_then(|q| q.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|q| {
                    let question_text = str_field(q, "question_text");
                    let model_answer = str_field(q, "model_answer");
                    if question_text.is_empty() || model_answer.is_empty() {
                        return None;
                    }
                    let kind = match str_field(q, "kind").as_str() {
                        k @ ("multiple_choice" | "true_false" | "problem") => k.to_string(),
                        _ => "short_answer".to_string(),
                    };
                    let likelihood = match str_field(q, "likelihood").as_str() {
                        l @ ("high" | "low") => l.to_string(),
                        _ => "medium".to_string(),
                    };
                    Some(json!({
                        "kind": kind,
                        "topic": str_field(q, "topic"),
                        "question_text": question_text,
                        "likelihood": likelihood,
                        "why": str_field(q, "why"),
                        "model_answer": model_answer,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let rank = |q: &Value| match q["likelihood"].as_str() {
        Some("high") => 0,
        Some("medium") => 1,
        _ => 2,
    };
    questions.sort_by_key(rank); // stable: keeps the model's order within a band
    questions.truncate(MAX_QUESTIONS);

    if topics.is_empty() {
        return None;
    }

    // The model is told this too, but the cap is enforced here: a syllabus-only
    // prediction must never present itself as high confidence.
    let mut confidence = match str_field(raw, "confidence").as_str() {
        "high" => 2,
        "medium" => 1,
        _ => 0,
    };
    if !has_past_exams && !has_notes {
        confidence = confidence.min(1);
    }
    let confidence = ["low", "medium", "high"][confidence];

    Some(json!({
        "summary": str_field(raw, "summary"),
        "confidence": confidence,
        "confidence_note": str_field(raw, "confidence_note"),
        "topics": topics,
        "questions": questions,
    }))
}

fn describe_exam(a: &Assignment) -> String {
    let mut s = format!("{} ({})", a.title, a.kind.as_str());
    if let Some(d) = &a.due_date {
        s.push_str(&format!(", date {d}"));
    }
    if let Some(desc) = a.description.as_deref().filter(|d| !d.trim().is_empty()) {
        s.push_str(&format!("\nDescription: {desc}"));
    }
    s
}

fn build_prompt(
    course_label: &str,
    exam: Option<&Assignment>,
    syllabus_text: &str,
    material: &str,
    past_exams: &str,
    weak: &[WeakTopic],
) -> String {
    let mut p = format!("Course: {course_label}\n");
    match exam {
        Some(a) => p.push_str(&format!("Upcoming exam: {}\n", describe_exam(a))),
        None => p.push_str("Upcoming exam: not specified -- predict for a typical exam in this course.\n"),
    }
    if !syllabus_text.is_empty() {
        p.push_str("\n---SYLLABUS---\n");
        p.push_str(syllabus_text);
    }
    if !material.is_empty() {
        p.push_str("\n\n---STUDENT NOTES / REVIEW SHEET / LECTURE MATERIAL---\n");
        p.push_str(material);
    }
    if !past_exams.is_empty() {
        p.push_str("\n\n---PAST EXAMS OR QUIZZES FOR THIS COURSE---\n");
        p.push_str(past_exams);
    }
    if !weak.is_empty() {
        p.push_str("\n\n---STUDENT'S WEAK TOPICS FROM PRACTICE TESTS (tailor study_tip only)---\n");
        for w in weak {
            p.push_str(&format!("- {} ({} of {} wrong)\n", w.topic, w.wrong, w.total));
        }
    }
    p.push_str(&format!(
        "\n\nReturn up to {MAX_TOPICS} topics ranked by likelihood and about 8 predicted practice questions."
    ));
    p
}

pub async fn generate_exam_prediction(
    pool: &SqlitePool,
    ai: &dyn AiProvider,
    course_id: &str,
    assignment_id: Option<&str>,
    material: Option<&str>,
    past_exams: Option<&str>,
) -> Result<ExamPrediction, DocumentError> {
    let course = courses::get(pool, course_id).await?.ok_or_else(|| DocumentError::CourseNotFound(course_id.to_string()))?;

    let exam = match assignment_id {
        Some(id) => {
            let a = assignments::get(pool, id).await?.filter(|a| a.course_id == course_id);
            Some(a.ok_or_else(|| CoreError::Validation("that exam doesn't belong to this course".into()))?)
        }
        None => None,
    };
    if let Some(a) = &exam {
        if !matches!(a.kind, AssignmentKind::Exam | AssignmentKind::Quiz) {
            return Err(CoreError::Validation("pick an exam or quiz to predict".into()).into());
        }
    }

    // Newest syllabi first; calendar-feed batches have no course_id so they are
    // not in this list. Capped so a long syllabus can't crowd out the student's
    // own material.
    let syllabi = syllabus::list_by_course(pool, course_id).await?;
    let syllabus_text = clip(
        &syllabi.iter().map(|s| s.raw_text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n"),
        MAX_SYLLABUS_CHARS,
    );
    let material = clip(material.map(str::trim).unwrap_or(""), MAX_MATERIAL_CHARS);
    let past_exams = clip(past_exams.map(str::trim).unwrap_or(""), MAX_MATERIAL_CHARS);

    if syllabus_text.is_empty() && material.is_empty() && past_exams.is_empty() {
        return Err(CoreError::Validation(
            "there is nothing to base a prediction on yet -- add the syllabus, paste your notes or a review sheet, or paste a past exam".into(),
        )
        .into());
    }

    let weak = exam_predictions::weak_topics(pool, course_id, 8).await?;
    let course_label = format!("{}{}", course.name, course.code.as_ref().map(|c| format!(" ({c})")).unwrap_or_default());
    let prompt = build_prompt(&course_label, exam.as_ref(), &syllabus_text, &material, &past_exams, &weak);

    let response = ai
        .extract_structured(ExtractionRequest { system_prompt: Some(SYSTEM_PROMPT.to_string()), prompt, json_schema: schema() })
        .await?;

    let result = normalize(&response.value, !past_exams.is_empty(), !material.is_empty())
        .ok_or_else(|| DocumentError::EmptyGeneration("exam prediction".into()))?;

    let title = match &exam {
        Some(a) => format!("{} — {}", course.name, a.title),
        None => format!("{} — exam prediction", course.name),
    };
    Ok(exam_predictions::create(pool, course_id, exam.as_ref().map(|a| a.id.as_str()), &title, &result).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> Value {
        json!({
            "summary": "s", "confidence": "high", "confidence_note": "n",
            "topics": [
                {"topic": "Low one", "likelihood": 20, "basis": "notes", "reasoning": "r", "evidence": ["e"], "study_tip": "t"},
                {"topic": "Top", "likelihood": 250, "basis": "bogus", "reasoning": "r", "evidence": [" x ", ""], "study_tip": "t"},
                {"topic": "  ", "likelihood": 99, "basis": "syllabus", "reasoning": "r", "evidence": [], "study_tip": "t"}
            ],
            "questions": [
                {"kind": "weird", "topic": "Top", "question_text": "q1", "likelihood": "low", "why": "w", "model_answer": "a"},
                {"kind": "problem", "topic": "Top", "question_text": "q2", "likelihood": "high", "why": "w", "model_answer": "a"},
                {"kind": "problem", "topic": "Top", "question_text": "no answer", "likelihood": "high", "why": "w", "model_answer": ""}
            ]
        })
    }

    #[test]
    fn sorts_clamps_and_drops_unusable_entries() {
        let out = normalize(&raw(), true, true).unwrap();
        let topics = out["topics"].as_array().unwrap();
        assert_eq!(topics.len(), 2);
        assert_eq!(topics[0]["topic"], "Top");
        assert_eq!(topics[0]["likelihood"], 100);
        assert_eq!(topics[0]["basis"], "general_knowledge");
        assert_eq!(topics[0]["evidence"], json!(["x"]));
        let questions = out["questions"].as_array().unwrap();
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0]["question_text"], "q2"); // high before low
        assert_eq!(questions[1]["kind"], "short_answer"); // unknown kind normalised
    }

    #[test]
    fn syllabus_only_cannot_claim_high_confidence() {
        assert_eq!(normalize(&raw(), false, false).unwrap()["confidence"], "medium");
        assert_eq!(normalize(&raw(), true, false).unwrap()["confidence"], "high");
    }

    #[test]
    fn no_topics_means_no_prediction() {
        assert!(normalize(&json!({"topics": [], "questions": []}), true, true).is_none());
        assert!(normalize(&json!({"nope": 1}), true, true).is_none());
    }

    #[test]
    fn clip_is_char_safe() {
        let s = "é".repeat(10);
        assert!(clip(&s, 3).starts_with("ééé"));
        assert_eq!(clip("short", 10), "short");
    }
}
