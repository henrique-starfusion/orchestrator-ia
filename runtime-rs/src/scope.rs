//! Comparação lexical de escopos, independente do sistema de arquivos.

use crate::models::TaskRecord;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Neighbor {
    pub id: String,
    pub scope: Vec<String>,
    pub status: crate::state::TaskState,
}

pub(crate) type Excluded = std::collections::BTreeMap<String, BTreeSet<String>>;

pub(crate) fn exclude_neighbors(
    files: &mut BTreeSet<String>,
    scope: &[String],
    written: &BTreeSet<String>,
    neighbors: &[Neighbor],
    excluded: &mut Excluded,
) {
    let outside = if normalize(scope).is_empty() {
        files.clone()
    } else {
        self::outside(files.iter(), scope)
    };
    files.retain(|path| {
        if !outside.contains(path) || written.contains(path) {
            return true;
        }
        if let Some(neighbor) = neighbors.iter().find(|n| {
            !n.scope.is_empty() && self::outside(std::iter::once(path), &n.scope).is_empty()
        }) {
            excluded
                .entry(neighbor.id.clone())
                .or_default()
                .insert(path.clone());
            return false;
        }
        true
    });
}

pub(crate) fn project_path(raw: &str) -> Option<String> {
    let text = raw.replace('\\', "/");
    let parts: Vec<_> = text
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

fn relative(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.starts_with(['/', '\\']) || text.contains('\0') {
        return None;
    }
    let path = project_path(text)?;
    let bytes = path.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
        return None;
    }
    Some(path)
}

pub fn declare(paths: &[String]) -> Result<Vec<String>, String> {
    paths
        .iter()
        .map(|p| {
            relative(p).ok_or_else(|| {
                format!("caminho de escopo inválido: {p:?}; esperado caminho relativo ao projeto")
            })
        })
        .collect::<Result<BTreeSet<_>, _>>()
        .map(|paths| paths.into_iter().collect())
}

pub fn normalize(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter_map(|p| relative(p))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn covers(prefix: &str, path: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn overlap(a: &[String], b: &[String]) -> bool {
    let folded = |paths: &[String]| {
        normalize(paths)
            .into_iter()
            .map(|p| p.to_lowercase())
            .collect::<Vec<_>>()
    };
    let (a, b) = (folded(a), folded(b));
    a.is_empty()
        || b.is_empty()
        || a.iter()
            .any(|x| b.iter().any(|y| covers(x, y) || covers(y, x)))
}

pub fn outside<'a>(
    files: impl IntoIterator<Item = &'a String>,
    scope: &[String],
) -> BTreeSet<String> {
    let mut scope = normalize(scope);
    if scope.is_empty() {
        return BTreeSet::new();
    }
    if cfg!(windows) {
        scope.iter_mut().for_each(|p| *p = p.to_lowercase());
    }
    files
        .into_iter()
        .filter(|file| {
            let path = if cfg!(windows) {
                file.replace('\\', "/").to_lowercase()
            } else {
                (*file).clone()
            };
            !scope.iter().any(|prefix| covers(prefix, &path))
        })
        .cloned()
        .collect()
}

pub(crate) fn missing(requested: &[String], scope: &[String]) -> Vec<String> {
    let valid: Vec<_> = requested
        .iter()
        .filter_map(|path| declare(std::slice::from_ref(path)).ok())
        .flatten()
        .collect();
    let mut seen = BTreeSet::new();
    outside(&valid, scope)
        .into_iter()
        .filter(|path| seen.insert(comparison_key(path)))
        .collect()
}

pub(crate) fn refused(task: &TaskRecord) -> Vec<String> {
    let paths = task
        .analysis
        .as_ref()
        .and_then(|analysis| analysis["user_scope_refused"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    missing(&paths, &task.constraints.scope)
}

pub(crate) fn comparison_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

pub fn effective(task: &TaskRecord) -> (Vec<String>, &'static str) {
    let declared = normalize(&task.constraints.scope);
    if !declared.is_empty() {
        return (declared, "declared");
    }
    let inferred: Vec<_> = task
        .analysis
        .as_ref()
        .and_then(|a| a["scope"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let inferred = normalize(&inferred);
    let origin = if inferred.is_empty() {
        "unknown"
    } else {
        "inferred"
    };
    (inferred, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_relative_sorted_and_unique() {
        assert_eq!(
            declare(&["z".into(), "./new\\path".into(), "new//path/".into()]).unwrap(),
            ["new/path", "z"]
        );
        for bad in [
            "",
            " ",
            ".",
            "/src",
            "\\\\host\\share",
            "C:src",
            "./C:/src",
            "src/../docs",
        ] {
            let error = declare(&[bad.into()]).unwrap_err();
            assert!(error.contains(&format!("{bad:?}")), "{error}");
        }
    }

    #[test]
    fn comparison_uses_segments_and_conservative_overlap() {
        let scope = ["src/auth".into()];
        let neighbor = ["src/authz".into()];
        let child = ["Src/Auth/a.rs".into()];
        assert!(!overlap(&scope, &neighbor));
        assert!(overlap(&child, &scope));
        assert!(overlap(&scope, &[]));
        assert!(overlap(&[], &neighbor));
        assert_eq!(
            outside(&["src/auth/a.rs".into(), "src/authz/a.rs".into()], &scope),
            BTreeSet::from(["src/authz/a.rs".into()])
        );
    }

    #[test]
    fn effective_scope_prefers_the_declaration() {
        let mut task = TaskRecord::new("pedido", "projeto");
        assert_eq!(effective(&task), (vec![], "unknown"));
        task.analysis = Some(serde_json::json!({"scope": ["./src/app.rs"]}));
        assert_eq!(effective(&task), (vec!["src/app.rs".into()], "inferred"));
        task.constraints.scope = vec!["new".into()];
        assert_eq!(effective(&task), (vec!["new".into()], "declared"));
    }
}
