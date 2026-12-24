use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

pub fn persona(request: &Value) -> Value {
    let transition = &request["transition"];
    if request["mode"] != transition["to"]
        || request["generation"].as_u64() <= transition["openGeneration"].as_u64()
        || request["wrongPath"] == true
    {
        return Value::Null;
    }
    let now = request["now"].as_u64().unwrap_or_default();
    let settling_until = transition["settlingUntil"]
        .as_u64()
        .unwrap_or_else(|| now.saturating_add(request["settleMs"].as_u64().unwrap_or_default()));
    let mut completed_at = transition["completedAt"].as_u64();
    let mut reconnecting_until = transition["reconnectingUntil"].as_u64();
    if completed_at.is_none() && now >= settling_until {
        completed_at = Some(now);
        reconnecting_until =
            Some(now.saturating_add(request["reconnectMs"].as_u64().unwrap_or_default()));
    }
    json!({
        "settlingUntil": settling_until,
        "completedAt": completed_at,
        "reconnectingUntil": reconnecting_until,
    })
}

fn string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn same_path(left: &Value, right: &Value) -> bool {
    string(left)
        .zip(string(right))
        .is_some_and(|(left, right)| left.to_lowercase() == right.to_lowercase())
}

fn receiver(path: &Value) -> bool {
    path.as_str().is_some_and(|path| {
        path.to_ascii_lowercase()
            .split_once("vid_1209")
            .is_some_and(|(_, products)| products.contains("pid_db08"))
    })
}

fn known_containers(identity: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    std::iter::once(&identity["containerId"])
        .chain(rows(&identity["containerIds"]))
        .filter_map(string)
        .map(str::to_lowercase)
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

pub fn containers(request: &Value) -> Value {
    json!(known_containers(&request["identity"]))
}

fn unique_id<'a>(container: &Value, identities: &'a Value) -> Option<&'a str> {
    let key = string(container)?.to_lowercase();
    let mut names = identities
        .as_object()?
        .iter()
        .filter(|(_, identity)| known_containers(identity).contains(&key));
    let (first, _) = names.next()?;
    names.next().is_none().then_some(first)
}

pub fn lookup(request: &Value) -> Value {
    json!(unique_id(&request["containerId"], &request["identities"]))
}

pub fn claim(request: &Value) -> Value {
    let (Some(id), Some(container)) = (
        string(&request["uniqueId"]),
        string(&request["containerId"]),
    ) else {
        return Value::Null;
    };
    let key = container.to_lowercase();
    let identities = &request["identities"];
    let existing = &identities[id];
    let primary = if request["bridgeOnly"] == true {
        existing["containerId"].clone()
    } else {
        json!(key)
    };
    let mut owned = known_containers(existing);
    let had_container = owned.contains(&key);
    if !had_container {
        owned.push(key.clone());
    }
    let mut changed = existing.is_null() || existing["containerId"] != primary || !had_container;
    let mut updates = Map::new();
    if let Some(identities) = identities.as_object() {
        for (candidate, identity) in identities {
            if candidate == id {
                updates.insert(
                    candidate.clone(),
                    with_containers(&identity["label"], &primary, &owned),
                );
                continue;
            }
            let mut remaining = known_containers(identity);
            let before = remaining.len();
            remaining.retain(|other| other != &key);
            if before == remaining.len() {
                updates.insert(candidate.clone(), identity.clone());
            } else {
                changed = true;
                let primary = &identity["containerId"];
                let primary =
                    if string(primary).is_some_and(|primary| primary.to_lowercase() == key) {
                        &Value::Null
                    } else {
                        primary
                    };
                updates.insert(
                    candidate.clone(),
                    with_containers(&identity["label"], primary, &remaining),
                );
            }
        }
    }
    if existing.is_null() {
        updates.insert(
            id.to_owned(),
            with_containers(&Value::Null, &primary, &owned),
        );
    }
    if changed {
        Value::Object(updates)
    } else {
        Value::Null
    }
}

fn with_containers(label: &Value, primary: &Value, containers: &[String]) -> Value {
    let mut row = json!({"label": label, "containerId": primary});
    let others: Vec<_> = containers
        .iter()
        .filter(|other| primary.as_str() != Some(other))
        .collect();
    if !others.is_empty() {
        row["containerIds"] = json!(primary
            .as_str()
            .into_iter()
            .chain(others.into_iter().map(String::as_str))
            .collect::<Vec<_>>());
    }
    row
}

fn id_for_row<'a>(row: &'a Value, request: &'a Value) -> Option<&'a str> {
    if same_path(&row["path"], &request["activePath"]) {
        if let Some(id) = string(&request["activeUniqueId"]) {
            return Some(id);
        }
    }
    row["uniqueId"]
        .as_str()
        .or_else(|| unique_id(&row["containerId"], &request["identities"]))
}

pub fn row_identity(request: &Value) -> Value {
    json!(id_for_row(&request["row"], request))
}

fn ordered(request: &Value, profile_id: impl Fn(usize) -> Option<String>) -> Vec<usize> {
    let mut indices: Vec<_> = (0..rows(&request["census"]).len()).collect();
    let ranks: HashMap<_, _> = request["identities"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys().enumerate())
        .map(|(rank, id)| (id, rank))
        .collect();
    let collation = rows(&request["collation"]);
    indices.sort_by_cached_key(|index| {
        let order = profile_id(*index)
            .and_then(|id| ranks.get(&id).copied())
            .unwrap_or(usize::MAX);
        let locale = collation
            .get(*index)
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX);
        (order, locale)
    });
    indices
}

pub fn order(request: &Value) -> Value {
    let ids = rows(&request["uniqueIds"]);
    json!(ordered(request, |index| ids
        .get(index)
        .and_then(string)
        .map(str::to_owned)))
}

fn unique_rows(rows: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut canonical: Vec<Value> = Vec::new();
    let mut indices: HashMap<String, usize> = HashMap::new();
    let priority =
        |row: &Value| u8::from(row["connected"] == true) * 4 + u8::from(row["selected"] == true);
    for row in rows {
        if let Some(id) = string(&row["uniqueId"]) {
            if let Some(&index) = indices.get(id) {
                if priority(&row) > priority(&canonical[index]) {
                    canonical[index] = row;
                }
                continue;
            }
            indices.insert(id.to_owned(), canonical.len());
        }
        canonical.push(row);
    }
    canonical
}

pub fn deduplicate(request: &Value) -> Value {
    json!(unique_rows(rows(&request["census"]).iter().cloned()))
}

pub fn project(request: &Value) -> Value {
    let census = rows(&request["census"]);
    let indices = ordered(request, |index| {
        id_for_row(&census[index], request).map(str::to_owned)
    });
    let projected = indices.into_iter().map(|index| {
        let row = &census[index];
        let unique_id = id_for_row(row, request);
        let connected = same_path(&row["path"], &request["activePath"]);
        let selected = connected
            || same_path(&row["path"], &request["selectedPath"])
            || unique_id.is_some_and(|id| request["selectedUniqueId"] == id);
        let name = unique_id
            .and_then(|id| request["identities"].get(id))
            .and_then(|identity| identity["label"].as_str());
        json!({"path": row["path"], "containerId": row["containerId"], "selected": selected,
            "connected": connected, "uniqueId": unique_id, "name": name})
    });
    json!(unique_rows(projected))
}

fn selected_identity(request: &Value) -> Option<&Value> {
    let id = string(&request["selectedUniqueId"])?;
    let mut matches = rows(&request["census"])
        .iter()
        .filter(|row| id_for_row(row, request) == Some(id));
    let first = matches.next()?;
    if same_path(&first["path"], &request["activePath"]) {
        return Some(first);
    }
    matches
        .find(|row| same_path(&row["path"], &request["activePath"]))
        .or(Some(first))
}

fn unnamed(request: &Value) -> impl Iterator<Item = &Value> {
    let checked: HashSet<_> = rows(&request["probedPaths"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    rows(&request["census"]).iter().filter(move |row| {
        id_for_row(row, request).is_none()
            && !checked.contains(
                row["path"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .as_str(),
            )
    })
}

pub fn follow(request: &Value) -> Value {
    let selected_path = &request["selectedPath"];
    if string(selected_path).is_none() {
        return json!({});
    }
    if let Some(moved) = selected_identity(request) {
        return if !receiver(&moved["path"]) && !same_path(&moved["path"], selected_path) {
            json!({"seen": true, "patch": {"selectedBridgePath": moved["path"]}})
        } else {
            json!({"seen": true})
        };
    }
    let selected_id = string(&request["selectedUniqueId"]);
    let census = rows(&request["census"]);
    let current = census
        .iter()
        .find(|row| same_path(&row["path"], selected_path));
    if current.is_some_and(|row| {
        let row_id = id_for_row(row, request);
        row_id.is_none() || selected_id.is_none() || row_id == selected_id
    }) {
        return json!({"seen": true});
    }
    if request["transitionActive"] == true
        || request["inGrace"] == true
        || (selected_id.is_some() && unnamed(request).next().is_some())
    {
        return json!({});
    }
    let [only] = census else { return json!({}) };
    if let Some(id) = id_for_row(only, request) {
        json!({"patch": {"selectedBridgePath": only["path"], "selectedBridgeUniqueId": id}})
    } else if selected_id.is_none() && !receiver(&only["path"]) {
        json!({"patch": {"selectedBridgePath": only["path"]}})
    } else {
        json!({})
    }
}

pub fn open(request: &Value) -> Value {
    let selected = &request["selectedPath"];
    let selected_id = string(&request["selectedUniqueId"]);
    let census = rows(&request["census"]);
    if census.is_empty() || (string(selected).is_none() && selected_id.is_none()) {
        return json!({"useDefault": string(selected).is_none(), "path": selected});
    }
    let leaving = |row: &Value| {
        let path = row["path"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        rows(&request["leavingUsbIds"])
            .iter()
            .filter_map(Value::as_str)
            .any(|id| path.contains(id))
    };
    if let Some(found) = selected_identity(request) {
        return if leaving(found) {
            json!({"path": null})
        } else {
            json!({"path": found["path"]})
        };
    }
    let Some(id) = selected_id else {
        if census.iter().any(|row| same_path(selected, &row["path"])) {
            return json!({"path": selected});
        }
        return if let [only] = census {
            json!({"path": only["path"]})
        } else {
            json!({"path": null})
        };
    };
    let mut candidates = unnamed(request).filter(|row| !leaving(row));
    let Some(first) = candidates.next() else {
        return json!({"path": null});
    };
    let chosen = if same_path(&first["path"], selected) {
        first
    } else {
        candidates
            .find(|row| same_path(&row["path"], selected))
            .unwrap_or(first)
    };
    json!({"path": chosen["path"], "probe": {"path": chosen["path"], "expectedUniqueId": id}})
}
