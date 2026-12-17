import { useEffect, useState } from "react";
import invoke from "../api";
import type { Assignment, ExamPrediction, PredictionBasis, PredictionConfidence } from "../types";
import { IconSparkle } from "../icons";

interface Props {
  courseId: string;
}

const BASIS_LABEL: Record<PredictionBasis, string> = {
  syllabus: "Syllabus",
  past_exam: "Past exam",
  notes: "Your notes",
  general_knowledge: "General knowledge",
};

const CONFIDENCE_BADGE: Record<PredictionConfidence, string> = {
  low: "badge-danger",
  medium: "badge-warning",
  high: "badge-success",
};

const QUESTION_KIND: Record<string, string> = {
  multiple_choice: "Multiple choice",
  true_false: "True / false",
  short_answer: "Short answer",
  problem: "Problem",
};

export function ExamPredictor({ courseId }: Props) {
  const [predictions, setPredictions] = useState<ExamPrediction[]>([]);
  const [exams, setExams] = useState<Assignment[]>([]);
  const [open, setOpen] = useState<ExamPrediction | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [assignmentId, setAssignmentId] = useState("");
  const [material, setMaterial] = useState("");
  const [pastExams, setPastExams] = useState("");
  const [generating, setGenerating] = useState(false);

  async function load() {
    setLoading(true);
    setError(null);
    try {
      const [list, assignments] = await Promise.all([
        invoke<ExamPrediction[]>("list_exam_predictions", { courseId }),
        invoke<Assignment[]>("list_assignments", { courseId }),
      ]);
      setPredictions(list);
      setExams(assignments.filter((a) => (a.kind === "exam" || a.kind === "quiz") && a.status !== "completed" && a.status !== "submitted"));
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [courseId]);

  async function predict() {
    setGenerating(true);
    setError(null);
    try {
      const created = await invoke<ExamPrediction>("generate_exam_prediction", {
        courseId,
        input: {
          assignment_id: assignmentId || null,
          material: material.trim() || null,
          past_exams: pastExams.trim() || null,
        },
      });
      await load();
      setOpen(created);
    } catch (e) {
      setError(String(e));
    } finally {
      setGenerating(false);
    }
  }

  async function remove(id: string) {
    setError(null);
    try {
      await invoke("delete_exam_prediction", { id });
      if (open?.id === id) setOpen(null);
      await load();
    } catch (e) {
      setError(String(e));
    }
  }

  if (loading) return <p className="hint">Loading…</p>;

  if (open) {
    const r = open.result;
    return (
      <div>
        {error && <div className="error-banner">{error}</div>}
        <div className="card">
          <div className="card-header">
            <div className="card-header-title">
              <IconSparkle />
              <h3>{open.title}</h3>
            </div>
            <button type="button" className="btn-ghost" onClick={() => setOpen(null)}>
              Back
            </button>
          </div>
          {!r ? (
            <p className="hint">This prediction couldn&rsquo;t be read. Delete it and run a new one.</p>
          ) : (
            <>
              <p>{r.summary}</p>
              <p className="hint">
                <span className={`badge ${CONFIDENCE_BADGE[r.confidence]}`}>{r.confidence} confidence</span> {r.confidence_note}
              </p>
              <p className="hint">
                This is an educated guess from what you gave it, not knowledge of the real exam. Study everything the exam
                covers; use this to decide what to study first.
              </p>
            </>
          )}
        </div>

        {r && (
          <>
            <div className="card">
              <h3>Most likely topics</h3>
              {r.topics.map((t) => (
                <div key={t.topic} className="extraction-card">
                  <div className="extraction-head">
                    <span className="extraction-title">{t.topic}</span>
                    <span className={`badge ${t.basis === "general_knowledge" ? "badge-neutral" : "badge-success"}`}>{BASIS_LABEL[t.basis]}</span>
                  </div>
                  <div className="likelihood-row">
                    <div className="progress-track" role="img" aria-label={`${t.likelihood}% likely`}>
                      <div className="progress-fill" style={{ width: `${t.likelihood}%` }} />
                    </div>
                    <span className="likelihood-pct">{t.likelihood}%</span>
                  </div>
                  {t.reasoning && <p className="hint">{t.reasoning}</p>}
                  {t.evidence.length > 0 && (
                    <ul className="evidence-list">
                      {t.evidence.map((e, i) => (
                        <li key={i}>{e}</li>
                      ))}
                    </ul>
                  )}
                  {t.study_tip && <p className="extraction-excerpt">Study tip: {t.study_tip}</p>}
                </div>
              ))}
            </div>

            {r.questions.length > 0 && (
              <div className="card">
                <h3>Practice these questions</h3>
                <p className="hint">Written to match the style of your material. Try answering before opening the answer.</p>
                {r.questions.map((q, i) => (
                  <div key={i} className="extraction-card">
                    <div className="extraction-head">
                      <span className="extraction-title">
                        {i + 1}. {q.question_text}
                      </span>
                      <span className={`badge ${q.likelihood === "high" ? "badge-danger" : q.likelihood === "medium" ? "badge-warning" : "badge-neutral"}`}>
                        {q.likelihood} likelihood
                      </span>
                    </div>
                    <p className="hint">
                      {QUESTION_KIND[q.kind] ?? q.kind}
                      {q.topic ? ` · ${q.topic}` : ""}
                      {q.why ? ` · ${q.why}` : ""}
                    </p>
                    <details className="predicted-answer">
                      <summary>Show answer</summary>
                      <p>{q.model_answer}</p>
                    </details>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>
    );
  }

  return (
    <div>
      {error && <div className="error-banner">{error}</div>}

      <div className="card">
        <h3>Predict my exam</h3>
        <p className="hint">
          Uses this course&rsquo;s syllabus plus whatever you add below. The more you give it &mdash; especially past exams &mdash; the more
          reliable the prediction.
        </p>
        <label className="field-label">Which exam?</label>
        <select value={assignmentId} onChange={(e) => setAssignmentId(e.target.value)}>
          <option value="">A typical exam in this course</option>
          {exams.map((a) => (
            <option key={a.id} value={a.id}>
              {a.title}
              {a.due_date ? ` (${a.due_date})` : ""}
            </option>
          ))}
        </select>
        <label className="field-label">Notes, review sheet or slide text (optional)</label>
        <textarea rows={5} value={material} onChange={(e) => setMaterial(e.target.value)} placeholder="Paste what your instructor covered or emphasised…" />
        <label className="field-label">Past exams or quizzes (optional, strongest signal)</label>
        <textarea rows={5} value={pastExams} onChange={(e) => setPastExams(e.target.value)} placeholder="Paste an old exam, quiz, or study-guide questions from this course…" />
        <div className="row" style={{ justifyContent: "flex-end" }}>
          <button type="button" disabled={generating} onClick={predict}>
            {generating ? "Predicting…" : "Predict"}
          </button>
        </div>
      </div>

      <div className="card">
        <h3>Past predictions</h3>
        {predictions.length === 0 ? (
          <p className="hint">No predictions yet.</p>
        ) : (
          <div className="table-scroll">
            <table>
              <tbody>
                {predictions.map((p) => (
                  <tr key={p.id} onClick={() => setOpen(p)} style={{ cursor: "pointer" }}>
                    <td>{p.title}</td>
                    <td className="num">{new Date(p.created_at).toLocaleDateString()}</td>
                    <td className="num">
                      <button
                        type="button"
                        className="btn-ghost"
                        onClick={(e) => {
                          e.stopPropagation();
                          remove(p.id);
                        }}
                      >
                        Delete
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
