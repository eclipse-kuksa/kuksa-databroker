/********************************************************************************
 * Copyright (c) 2026 Contributors to the Eclipse Foundation
 *
 * See the NOTICE file(s) distributed with this work for additional
 * information regarding copyright ownership.
 *
 * This program and the accompanying materials are made available under the
 * terms of the Apache License 2.0 which is available at
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * SPDX-License-Identifier: Apache-2.0
 ********************************************************************************/

//! VISS path selection: a request root plus an optional paths filter whose
//! entries are relative to that root (VISS 3.1 §7.1).

use crate::broker::{AuthorizedAccess, Metadata};
use crate::glob::Matcher;

#[derive(Debug, PartialEq)]
pub enum SelectionError {
    /// A paths filter was given for a root containing a wildcard.
    WildcardRoot,
    /// A paths filter was given without any paths.
    EmptyFilter,
    /// The pattern is not a valid path or wildcard expression.
    InvalidPattern(String),
    /// The pattern matched no entry.
    NotFound(String),
}

/// Joins each filter path under `root`. The root itself is not selected.
pub fn relative_patterns(root: &str, filter: Vec<String>) -> Result<Vec<String>, SelectionError> {
    if root.contains('*') {
        return Err(SelectionError::WildcardRoot);
    }
    if filter.is_empty() {
        return Err(SelectionError::EmptyFilter);
    }
    Ok(filter
        .into_iter()
        .map(|path| format!("{root}.{path}"))
        .collect())
}

/// Expands each pattern (wildcards, or a branch to its descendants) to the
/// matching entries. Every pattern must match at least one entry. Entries are
/// returned in pattern order, sorted by path within a pattern, each once.
pub async fn resolve(
    broker: &AuthorizedAccess<'_, '_>,
    patterns: &[String],
) -> Result<Vec<Metadata>, SelectionError> {
    let matchers = patterns
        .iter()
        .map(|pattern| {
            Matcher::new(pattern).map_err(|_| SelectionError::InvalidPattern(pattern.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Each entry is stored once, under the first pattern matching it; `matched`
    // tracks patterns whose entries were all claimed by an earlier pattern.
    let mut matches: Vec<Vec<Metadata>> = vec![Vec::new(); matchers.len()];
    let mut matched = vec![false; matchers.len()];
    broker
        .for_each_entry(|entry| {
            let metadata = entry.metadata();
            let mut first = None;
            for (index, matcher) in matchers.iter().enumerate() {
                if matcher.is_match(&metadata.glob_path) {
                    matched[index] = true;
                    first.get_or_insert(index);
                }
            }
            if let Some(index) = first {
                matches[index].push(metadata.clone());
            }
        })
        .await;

    if let Some(index) = matched.iter().position(|matched| !matched) {
        return Err(SelectionError::NotFound(patterns[index].clone()));
    }
    let mut selected = Vec::new();
    for mut found in matches {
        found.sort_by(|a, b| a.path.cmp(&b.path));
        selected.extend(found);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{ChangeType, DataBroker, DataType, EntryType};
    use crate::permissions;

    async fn add(broker: &AuthorizedAccess<'_, '_>, path: &str) {
        broker
            .add_entry(
                path.to_owned(),
                DataType::Int32,
                ChangeType::OnChange,
                EntryType::Sensor,
                String::new(),
                None,
                None,
                None,
                None,
            )
            .await
            .expect("add entry");
    }

    fn paths(selected: &[Metadata]) -> Vec<&str> {
        selected
            .iter()
            .map(|metadata| metadata.path.as_str())
            .collect()
    }

    #[test]
    fn relative_patterns_join_under_root() {
        assert_eq!(
            relative_patterns("Vehicle", vec!["Speed".into(), "Cabin.*".into()]),
            Ok(vec![
                "Vehicle.Speed".to_owned(),
                "Vehicle.Cabin.*".to_owned()
            ])
        );
        assert_eq!(
            relative_patterns("Vehicle.*", vec!["Speed".into()]),
            Err(SelectionError::WildcardRoot)
        );
        assert_eq!(
            relative_patterns("Vehicle", vec![]),
            Err(SelectionError::EmptyFilter)
        );
    }

    #[tokio::test]
    async fn resolve_expands_leaves_branches_and_wildcards() {
        let broker = DataBroker::default();
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        add(&access, "Vehicle.Speed").await;
        add(&access, "Vehicle.Cabin.Door.IsOpen").await;
        add(&access, "Vehicle.Cabin.Door.IsLocked").await;

        let leaf = resolve(&access, &["Vehicle.Speed".to_owned()])
            .await
            .unwrap();
        assert_eq!(paths(&leaf), vec!["Vehicle.Speed"]);

        let branch = resolve(&access, &["Vehicle.Cabin".to_owned()])
            .await
            .unwrap();
        assert_eq!(
            paths(&branch),
            vec!["Vehicle.Cabin.Door.IsLocked", "Vehicle.Cabin.Door.IsOpen"]
        );

        let wildcard = resolve(&access, &["Vehicle.Cabin.Door.*".to_owned()])
            .await
            .unwrap();
        assert_eq!(wildcard.len(), 2);
    }

    #[tokio::test]
    async fn resolve_deduplicates_and_keeps_pattern_order() {
        let broker = DataBroker::default();
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        add(&access, "Vehicle.Speed").await;
        add(&access, "Vehicle.Rpm").await;

        let selected = resolve(
            &access,
            &[
                "Vehicle.Speed".to_owned(),
                "Vehicle.Rpm".to_owned(),
                "Vehicle.Speed".to_owned(),
            ],
        )
        .await
        .unwrap();
        assert_eq!(paths(&selected), vec!["Vehicle.Speed", "Vehicle.Rpm"]);
    }

    #[tokio::test]
    async fn resolve_assigns_overlapping_matches_to_first_pattern() {
        let broker = DataBroker::default();
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        add(&access, "Vehicle.Speed").await;
        add(&access, "Vehicle.Rpm").await;

        // "Vehicle.Speed" is fully covered by "Vehicle" but is still found.
        let selected = resolve(&access, &["Vehicle".to_owned(), "Vehicle.Speed".to_owned()])
            .await
            .unwrap();
        assert_eq!(paths(&selected), vec!["Vehicle.Rpm", "Vehicle.Speed"]);
    }

    #[tokio::test]
    async fn resolve_reports_unmatched_and_invalid_patterns() {
        let broker = DataBroker::default();
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        add(&access, "Vehicle.Speed").await;

        assert_eq!(
            resolve(&access, &["Vehicle.Unknown".to_owned()])
                .await
                .unwrap_err(),
            SelectionError::NotFound("Vehicle.Unknown".to_owned())
        );
        assert!(matches!(
            resolve(&access, &["Vehicle..Speed".to_owned()]).await,
            Err(SelectionError::InvalidPattern(_))
        ));
    }
}
