use crate::problem::{Language, Problem};
use crate::receipt::stable_hash;
use csv::StringRecord;
use std::path::Path;

const LETTERS: [&str; 4] = ["A", "B", "C", "D"];

#[derive(Debug, Clone, Default)]
pub struct GpqaImportResult {
    pub problems: Vec<Problem>,
    pub skipped: usize,
}

#[derive(Debug)]
pub enum GpqaImportError {
    Csv(csv::Error),
    /// A required header is absent — wrong file or upstream schema change.
    MissingColumn(String),
}

impl std::fmt::Display for GpqaImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Csv(err) => write!(f, "csv import failed: {err}"),
            Self::MissingColumn(name) => write!(
                f,
                "required GPQA column '{name}' not found in the header row — is this \
                 the gpqa_main.csv from Idavidrein/gpqa?"
            ),
        }
    }
}

impl std::error::Error for GpqaImportError {}

impl From<csv::Error> for GpqaImportError {
    fn from(value: csv::Error) -> Self {
        Self::Csv(value)
    }
}

/// Column positions resolved FROM THE HEADER ROW by name — the real HF
/// gpqa_main.csv carries ~20 columns (expert annotations, timings, canary)
/// and the five we need are not at fixed positions. Positional parsing
/// would silently misread the file (codex R0 defect, fixed on transfer).
struct Columns {
    record_id: usize,
    question: usize,
    correct: usize,
    incorrect: [usize; 3],
}

impl Columns {
    fn from_headers(headers: &StringRecord) -> Result<Self, GpqaImportError> {
        let find = |name: &str| -> Result<usize, GpqaImportError> {
            headers
                .iter()
                .position(|h| h.trim() == name)
                .ok_or_else(|| GpqaImportError::MissingColumn(name.to_string()))
        };
        Ok(Self {
            record_id: find("Record ID")?,
            question: find("Question")?,
            correct: find("Correct Answer")?,
            incorrect: [
                find("Incorrect Answer 1")?,
                find("Incorrect Answer 2")?,
                find("Incorrect Answer 3")?,
            ],
        })
    }
}

pub fn import_gpqa_csv(
    path: &Path,
    limit: Option<usize>,
) -> Result<GpqaImportResult, GpqaImportError> {
    let mut reader = csv::ReaderBuilder::new().trim(csv::Trim::None).from_path(path)?;
    let cols = Columns::from_headers(reader.headers()?)?;
    let mut result = GpqaImportResult::default();
    for row in reader.records() {
        if limit.is_some_and(|cap| result.problems.len() >= cap) {
            break;
        }
        let record = row?;
        match record_to_problem(&record, &cols) {
            Some(problem) => result.problems.push(problem),
            None => result.skipped += 1,
        }
    }
    Ok(result)
}

fn record_to_problem(record: &StringRecord, cols: &Columns) -> Option<Problem> {
    let record_id = field(record, cols.record_id)?;
    let question = field(record, cols.question)?;
    let correct = field(record, cols.correct)?;
    let incorrect_1 = field(record, cols.incorrect[0])?;
    let incorrect_2 = field(record, cols.incorrect[1])?;
    let incorrect_3 = field(record, cols.incorrect[2])?;

    if question.is_empty()
        || correct.is_empty()
        || incorrect_1.is_empty()
        || incorrect_2.is_empty()
        || incorrect_3.is_empty()
    {
        return None;
    }

    let shuffled = shuffled_choices(record_id, [correct, incorrect_1, incorrect_2, incorrect_3]);
    let answer_index = shuffled
        .iter()
        .position(|choice| choice.is_correct)
        .expect("correct answer present in 4-way choice set");
    let answer_key = LETTERS[answer_index].to_string();
    let prompt = format!(
        "{question}\n\nA) {}\nB) {}\nC) {}\nD) {}",
        shuffled[0].text, shuffled[1].text, shuffled[2].text, shuffled[3].text
    );

    Some(Problem {
        id: format!("gpqa/{record_id}"),
        source: "gpqa".into(),
        // GPQA is multiple-choice, but the bench schema still requires a
        // language; Python is unused on this answer-key path.
        language: Language::Python,
        prompt,
        tests: vec![],
        // Deliberately None: GPQA is gated anti-leak data, so public release
        // date is not an honest trainability boundary. Contamination stays
        // Unknown rather than pretending tasks predate or postdate a cutoff.
        release_date: None,
        answer_key: Some(answer_key),
        func_name: None,
        starter_code: None,
        public_tests: 0,
        metadata: Default::default(),
    })
}

fn field<'a>(record: &'a StringRecord, index: usize) -> Option<&'a str> {
    record.get(index).map(str::trim)
}

#[derive(Clone, Copy)]
struct Choice<'a> {
    text: &'a str,
    is_correct: bool,
}

fn shuffled_choices<'a>(record_id: &str, answers: [&'a str; 4]) -> [Choice<'a>; 4] {
    let mut choices = [
        Choice {
            text: answers[0],
            is_correct: true,
        },
        Choice {
            text: answers[1],
            is_correct: false,
        },
        Choice {
            text: answers[2],
            is_correct: false,
        },
        Choice {
            text: answers[3],
            is_correct: false,
        },
    ];
    let mut state = lcg_seed(record_id);
    for i in (1..choices.len()).rev() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let j = (state % ((i + 1) as u64)) as usize;
        choices.swap(i, j);
    }
    choices
}

fn lcg_seed(record_id: &str) -> u64 {
    let digest = stable_hash(&("gpqa/v1", record_id));
    u64::from_str_radix(&digest[..16], 16).expect("stable hash hex prefix parses as u64")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn import_fixture(csv: &str, limit: Option<usize>) -> GpqaImportResult {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(file.path(), csv).unwrap();
        import_gpqa_csv(file.path(), limit).unwrap()
    }

    #[test]
    fn happy_path_imports_problem_with_answer_key() {
        let csv = concat!(
            "Record ID,Question,Correct Answer,Incorrect Answer 1,Incorrect Answer 2,Incorrect Answer 3\n",
            "rec-1,What is 2+2?,4,3,5,22\n",
        );

        let result = import_fixture(csv, None);
        assert_eq!(result.skipped, 0);
        assert_eq!(result.problems.len(), 1);
        let problem = &result.problems[0];
        assert_eq!(problem.id, "gpqa/rec-1");
        assert_eq!(problem.source, "gpqa");
        assert_eq!(problem.language, Language::Python);
        assert!(problem.tests.is_empty());
        assert_eq!(problem.release_date, None);
        assert_eq!(problem.func_name, None);
        assert_eq!(problem.starter_code, None);
        assert_eq!(problem.public_tests, 0);
        let key = problem.answer_key.as_deref().unwrap();
        assert!(matches!(key, "A" | "B" | "C" | "D"));
        assert!(problem.prompt.contains("What is 2+2?"));
        assert!(problem.prompt.contains("A) "));
        assert!(problem.prompt.contains("B) "));
        assert!(problem.prompt.contains("C) "));
        assert!(problem.prompt.contains("D) "));
    }

    #[test]
    fn deterministic_shuffle_is_stable_for_same_record_id() {
        let csv = concat!(
            "Record ID,Question,Correct Answer,Incorrect Answer 1,Incorrect Answer 2,Incorrect Answer 3\n",
            "same-id,Pick the true statement.,Correct,Foil 1,Foil 2,Foil 3\n",
        );

        let first = import_fixture(csv, None);
        let second = import_fixture(csv, None);
        assert_eq!(first.problems[0].answer_key, second.problems[0].answer_key);
        assert_eq!(first.problems[0].prompt, second.problems[0].prompt);
    }

    #[test]
    fn invalid_rows_are_skipped_and_counted() {
        let csv = concat!(
            "Record ID,Question,Correct Answer,Incorrect Answer 1,Incorrect Answer 2,Incorrect Answer 3\n",
            "ok-1,Valid prompt,Right,Wrong 1,Wrong 2,Wrong 3\n",
            "bad-1,   ,Right,Wrong 1,Wrong 2,Wrong 3\n",
            "bad-2,Missing one,Right,,Wrong 2,Wrong 3\n",
        );

        let result = import_fixture(csv, None);
        assert_eq!(result.problems.len(), 1);
        assert_eq!(result.skipped, 2);
        assert_eq!(result.problems[0].id, "gpqa/ok-1");
    }

    #[test]
    fn columns_resolved_by_header_name_not_position() {
        // real gpqa_main.csv scatters these among ~20 columns
        let csv = concat!(
            "Pre-Revision Question,Question,Extra,Correct Answer,Canary,Incorrect Answer 3,Incorrect Answer 1,Incorrect Answer 2,Record ID\n",
            "old text,What is 2+2?,x,4,guid,22,3,5,rec-9\n",
        );
        let result = import_fixture(csv, None);
        assert_eq!(result.problems.len(), 1);
        assert_eq!(result.problems[0].id, "gpqa/rec-9");
        assert!(result.problems[0].prompt.contains("What is 2+2?"));
        assert!(!result.problems[0].prompt.contains("old text"));
    }

    #[test]
    fn missing_column_is_a_loud_error() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "Question,Correct Answer\nq,a\n").unwrap();
        let err = import_gpqa_csv(file.path(), None).unwrap_err();
        assert!(err.to_string().contains("Record ID"));
    }

    #[test]
    fn limit_caps_imported_problems_not_raw_rows() {
        let csv = concat!(
            "Record ID,Question,Correct Answer,Incorrect Answer 1,Incorrect Answer 2,Incorrect Answer 3\n",
            "bad-1,   ,Right,Wrong 1,Wrong 2,Wrong 3\n",
            "ok-1,Prompt one,Right,Wrong 1,Wrong 2,Wrong 3\n",
            "ok-2,Prompt two,Right,Wrong 1,Wrong 2,Wrong 3\n",
        );

        let result = import_fixture(csv, Some(1));
        assert_eq!(result.problems.len(), 1);
        assert_eq!(result.skipped, 1);
        assert_eq!(result.problems[0].id, "gpqa/ok-1");
    }
}
