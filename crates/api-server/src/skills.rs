//! Skill registry (M2-09, ADR-030): the browser-use layout convention
//! made native — `<skills_root>/<name>/SKILL.md` (required) plus an
//! optional `agent_helpers.py`, stored under `data_root/skills`. The
//! FILES are the source of truth (the worker reads them directly); the
//! API validates and serves them. Validation is honest: frontmatter
//! name must match the directory, description is required, and a
//! helper file must compile under the platform's python3 before it is
//! stored (a syntax error is a 400 with the line number, never a
//! mid-run surprise).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::Json;
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use crate::queries::ControlPlaneState;

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new().route("/api/v1/skills", get(list)).route(
        "/api/v1/skills/{skill_name}",
        get(detail).put(create).delete(remove),
    )
}

fn err(status: StatusCode, detail: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "detail": detail })))
}

fn ok(value: Value) -> Json<Value> {
    Json(value)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn skills_root(state: &ControlPlaneState) -> PathBuf {
    state.config.data_root.join("skills")
}

/// Minimal frontmatter extraction mirroring the worker's parser
/// (python/host_worker/skills.py): `---` fenced, top-level scalars.
/// Returns (name, description) or an error string.
fn parse_frontmatter(text: &str) -> Result<(String, String), String> {
    let stripped = text.trim();
    if !stripped.starts_with("---") {
        return Err("SKILL.md must start with a '---' frontmatter fence".into());
    }
    let lines: Vec<&str> = stripped.lines().collect();
    let end = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| l.trim() == "---")
        .map(|(i, _)| i)
        .ok_or("SKILL.md frontmatter is not closed with '---'")?;
    let mut name = String::new();
    let mut description = String::new();
    for line in &lines[1..end] {
        if line.trim().is_empty() || line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let v = value.trim().trim_matches('"').trim_matches('\'');
            match key.trim() {
                "name" => name = v.to_string(),
                "description" => description = v.to_string(),
                _ => {}
            }
        }
    }
    if name.is_empty() {
        return Err("SKILL.md frontmatter is missing 'name'".into());
    }
    if description.is_empty() {
        return Err("SKILL.md frontmatter is missing 'description'".into());
    }
    Ok((name, description))
}

/// Compile-check `agent_helpers.py` with the platform python3
/// (blocking child in a worker thread; the check is fast and local).
/// Returns Err with the honest reason (syntax error incl. line, or
/// python3 unavailable).
async fn python_syntax_check(source: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let owned = source.to_string();
    let result = tokio::task::spawn_blocking(move || {
        let mut child = Command::new("python3")
            .arg("-I")
            .arg("-c")
            .arg("import sys; src=sys.stdin.read(); compile(src, 'agent_helpers.py', 'exec')")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(owned.as_bytes());
        }
        let output = child.wait_with_output()?;
        Ok::<_, std::io::Error>(output)
    })
    .await
    .map_err(|e| format!("syntax check task failed: {e}"))?;
    let output = result.map_err(|e| format!("python3 unavailable for syntax check: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The traceback is noisy; prefer the line naming the file (it
    // carries the line number), fall back to the bare error line.
    let lines: Vec<&str> = stderr.lines().collect();
    let summary = lines
        .iter()
        .find(|l| l.contains("agent_helpers.py"))
        .or_else(|| lines.iter().find(|l| l.contains("Error")))
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| "syntax error".to_string());
    Err(summary)
}

fn summary_entry(dir: &Path) -> Value {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let skill_md = std::fs::read_to_string(dir.join("SKILL.md")).unwrap_or_default();
    let (name_fm, description) =
        parse_frontmatter(&skill_md).unwrap_or((name.clone(), String::new()));
    json!({
        "name": name,
        "frontmatterName": name_fm,
        "description": description,
        "hasHelpers": dir.join("agent_helpers.py").is_file(),
    })
}

async fn list(State(state): State<Arc<ControlPlaneState>>) -> Json<Value> {
    let root = skills_root(&state);
    let mut entries = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && p.join("SKILL.md").is_file() {
                entries.push(summary_entry(&p));
            }
        }
    }
    entries.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    ok(json!({ "skills": entries }))
}

async fn detail(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(skill_name): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !valid_name(&skill_name) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid skill name"));
    }
    let dir = skills_root(&state).join(&skill_name);
    let skill_md = std::fs::read_to_string(dir.join("SKILL.md"))
        .map_err(|_| err(StatusCode::NOT_FOUND, "skill not found"))?;
    let (name, description) =
        parse_frontmatter(&skill_md).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
    let helpers = std::fs::read_to_string(dir.join("agent_helpers.py")).ok();
    let mut v = json!({
        "name": name,
        "description": description,
        "skillMd": skill_md,
        "hasHelpers": helpers.is_some(),
    });
    if let Some(py) = helpers {
        v["helpersPy"] = json!(py);
    }
    Ok(ok(v))
}

async fn create(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(skill_name): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let Json(body) = body.ok_or_else(|| err(StatusCode::BAD_REQUEST, "request body required"))?;
    if !valid_name(&skill_name) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid skill name (lowercase letters, digits, '-', '_', <=64 chars)",
        ));
    }
    let skill_md = body
        .get("skillMd")
        .and_then(Value::as_str)
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "skillMd is required"))?;
    let (name, description) =
        parse_frontmatter(skill_md).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
    if name != skill_name {
        return Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("SKILL.md name '{name}' does not match the directory '{skill_name}'"),
        ));
    }
    let helpers_py = body.get("helpersPy").and_then(Value::as_str);
    if let Some(py) = helpers_py {
        if py.trim().is_empty() {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "helpersPy, when present, must be non-empty",
            ));
        }
        python_syntax_check(py)
            .await
            .map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
    }
    let dir = skills_root(&state).join(&skill_name);
    std::fs::create_dir_all(&dir)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &format!("mkdir: {e}")))?;
    std::fs::write(dir.join("SKILL.md"), skill_md).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("write SKILL.md: {e}"),
        )
    })?;
    match helpers_py {
        Some(py) => std::fs::write(dir.join("agent_helpers.py"), py).map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("write helpers: {e}"),
            )
        })?,
        None => {
            let stale = dir.join("agent_helpers.py");
            if stale.exists() {
                let _ = std::fs::remove_file(&stale);
            }
        }
    }
    Ok(ok(json!({
        "name": name,
        "description": description,
        "hasHelpers": helpers_py.is_some(),
        "skillDir": dir.display().to_string(),
    })))
}

async fn remove(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(skill_name): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !valid_name(&skill_name) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid skill name"));
    }
    let dir = skills_root(&state).join(&skill_name);
    if !dir.join("SKILL.md").is_file() {
        return Err(err(StatusCode::NOT_FOUND, "skill not found"));
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &format!("delete: {e}")))?;
    Ok(ok(json!({ "deleted": skill_name })))
}
