-- One row per "what will be on this exam?" run. The prediction itself is a
-- single JSON blob (topics + predicted questions + confidence) because it is
-- always read and written as a whole, like practice_attempts.answers_json, and
-- its shape is the model's output normalised by document-engine -- not
-- something queried per field. `assignment_id` is the exam/quiz it targets,
-- SET NULL (not CASCADE) so deleting the assignment keeps the study value.
CREATE TABLE exam_predictions (
    id TEXT PRIMARY KEY,
    course_id TEXT NOT NULL REFERENCES courses(id) ON DELETE CASCADE,
    assignment_id TEXT REFERENCES assignments(id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX idx_exam_predictions_course ON exam_predictions(course_id);
