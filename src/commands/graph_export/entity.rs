//! The node that a name given on the command line stands for.

use crate::platform::urn::{SYMBOL_URN_PREFIX, TEST_URN_PREFIX};
use crate::state::storage_cozo::CozoStorage;
use cozo::{DataValue, ScriptMutability};
use miette::{Result, miette};
use std::collections::{BTreeMap, BTreeSet};

const BY_ID: &str = "wanted[id] <- $names\n?[id, file] := wanted[id], *node{id}, file = ''";
// A node without `qualified_name` is of an older release: its name may be shared.
const BY_QUALIFIED_NAME: &str = "wanted[name] <- $names\n\
     ?[id, file] := *node{id, category: $category, metadata}, \
     name = maybe_get(metadata, 'qualified_name'), wanted[name], \
     file = maybe_get(metadata, 'file_path')";
const BY_PLAIN_NAME: &str = "wanted[label] <- $names\n\
     ?[id, file] := *node{id, category: $category, label, metadata}, wanted[label], \
     !is_null(maybe_get(metadata, 'qualified_name')), \
     file = maybe_get(metadata, 'file_path')";

/// The id of `entity`: an id as it is, or else the only symbol with that name.
/// An id of an older release counts as its name. `None` when nothing has it,
/// an error that lists the candidates when several symbols have it.
pub(crate) fn resolve_entity(cozo: &CozoStorage, entity: &str) -> Result<Option<String>> {
    if !matches(cozo, BY_ID, entity, "")?.is_empty() {
        return Ok(Some(entity.to_string()));
    }
    let (category, name) = match entity.strip_prefix(TEST_URN_PREFIX) {
        Some(name) => ("test", name),
        None => (
            "symbol",
            entity.strip_prefix(SYMBOL_URN_PREFIX).unwrap_or(entity),
        ),
    };
    let mut found = matches(cozo, BY_QUALIFIED_NAME, name, category)?;
    if found.is_empty() {
        found = matches(cozo, BY_PLAIN_NAME, name, category)?;
    }
    if found.len() > 1 {
        let list: Vec<String> = found
            .iter()
            .map(|(id, file)| format!("  {id}  ({file})"))
            .collect();
        return Err(miette!(
            "'{entity}' names {} symbols; pass one of these ids:\n{}",
            found.len(),
            list.join("\n")
        ));
    }
    Ok(found.pop_first().map(|(id, _)| id))
}

/// The message for a name that nothing in the graph has.
pub(crate) fn not_in_graph(cozo: &CozoStorage, entity: &str) -> String {
    let notice = cozo
        .graph_refresh_notice()
        .or_else(|| cozo.graph_not_built_notice());
    match notice {
        Some(notice) => format!("entity not in graph: {entity}\n{notice}"),
        None => format!("entity not in graph: {entity}"),
    }
}

fn matches(
    cozo: &CozoStorage,
    script: &str,
    name: &str,
    category: &str,
) -> Result<BTreeSet<(String, String)>> {
    let names = DataValue::List(Box::new(vec![DataValue::List(Box::new(vec![
        DataValue::Str(name.into()),
    ]))]));
    let mut params = BTreeMap::from([("names".to_string(), names)]);
    if !category.is_empty() {
        params.insert("category".to_string(), DataValue::Str(category.into()));
    }
    let res = cozo.run_script_with_params(script, params, ScriptMutability::Immutable)?;
    Ok(res
        .rows
        .iter()
        .filter_map(|row| match (row.first(), row.get(1)) {
            (Some(DataValue::Str(id)), Some(DataValue::Str(file))) => {
                Some((id.to_string(), file.to_string()))
            }
            _ => None,
        })
        .collect())
}
