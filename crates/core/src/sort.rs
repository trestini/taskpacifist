use std::cmp::Ordering;
use std::collections::HashMap;

use uuid::Uuid;

use crate::model::{Computed, Task};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortField {
    pub name: String,
    pub descending: bool,
}

pub fn parse_sort(spec: &str) -> Vec<SortField> {
    spec.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|part| {
            let part = part.strip_suffix('/').unwrap_or(part);
            let (name, descending) = if let Some(stripped) = part.strip_suffix('-') {
                (stripped, true)
            } else if let Some(stripped) = part.strip_suffix('+') {
                (stripped, false)
            } else {
                (part, false)
            };
            SortField {
                name: name.to_ascii_lowercase(),
                descending,
            }
        })
        .collect()
}

fn cmp_option<T: Ord>(a: &Option<T>, b: &Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            let ord = a.cmp(b);
            if descending { ord.reverse() } else { ord }
        }
        // Missing values sort last regardless of direction.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn priority_rank(priority: &Option<String>) -> Option<u8> {
    priority
        .as_deref()
        .map(|p| match p.to_ascii_uppercase().as_str() {
            "H" => 3,
            "M" => 2,
            "L" => 1,
            _ => 0,
        })
}

fn cmp_string_opt(a: &Option<String>, b: &Option<String>, descending: bool) -> Ordering {
    let a_lower = a.as_ref().map(|s| s.to_ascii_lowercase());
    let b_lower = b.as_ref().map(|s| s.to_ascii_lowercase());
    cmp_option(&a_lower, &b_lower, descending)
}

fn compare_field(field: &SortField, a: &Task, b: &Task, ca: &Computed, cb: &Computed) -> Ordering {
    let desc = field.descending;
    match field.name.as_str() {
        "id" => cmp_option(&Some(a.id), &Some(b.id), desc),
        "revision" => cmp_option(&Some(a.revision), &Some(b.revision), desc),
        "uuid" => cmp_option(&Some(a.uuid.to_string()), &Some(b.uuid.to_string()), desc),
        "description" => cmp_string_opt(
            &Some(a.description.clone()),
            &Some(b.description.clone()),
            desc,
        ),
        "status" => cmp_string_opt(
            &Some(a.status.as_str().to_string()),
            &Some(b.status.as_str().to_string()),
            desc,
        ),
        "project" => cmp_string_opt(
            &Some(a.project.clone().unwrap_or_default()),
            &Some(b.project.clone().unwrap_or_default()),
            desc,
        ),
        "priority" => cmp_option(
            &priority_rank(&a.priority),
            &priority_rank(&b.priority),
            desc,
        ),
        "due" => cmp_option(&a.due, &b.due, desc),
        "scheduled" => cmp_option(&a.scheduled, &b.scheduled, desc),
        "wait" => cmp_option(&a.wait, &b.wait, desc),
        "until" => cmp_option(&a.until, &b.until, desc),
        "entry" => cmp_option(&Some(a.entry.clone()), &Some(b.entry.clone()), desc),
        "modified" => cmp_option(&Some(a.modified.clone()), &Some(b.modified.clone()), desc),
        "start" => cmp_option(&a.start, &b.start, desc),
        "end" => cmp_option(&a.end, &b.end, desc),
        "urgency" => {
            let ord = ca.urgency.total_cmp(&cb.urgency);
            if desc { ord.reverse() } else { ord }
        }
        "project_or_description" => cmp_string_opt(&a.project, &b.project, desc).then_with(|| {
            cmp_string_opt(
                &Some(a.description.clone()),
                &Some(b.description.clone()),
                desc,
            )
        }),
        other => {
            let av = a.get_attribute(other);
            let bv = b.get_attribute(other);
            cmp_string_opt(&av, &bv, desc)
        }
    }
}

pub fn sort_tasks(tasks: &mut [Task], computed: &HashMap<Uuid, Computed>, sort: &[SortField]) {
    if sort.is_empty() {
        return;
    }
    let empty = Computed {
        urgency: 0.0,
        virtual_tags: Vec::new(),
        is_blocked: false,
        is_blocking: false,
        is_ready: false,
    };
    tasks.sort_by(|a, b| {
        let ca = computed.get(&a.uuid).unwrap_or(&empty);
        let cb = computed.get(&b.uuid).unwrap_or(&empty);
        for field in sort {
            let ord = compare_field(field, a, b, ca, cb);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.id.cmp(&b.id)
    });
}
