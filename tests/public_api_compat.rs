//! Source compatibility with the published 0.1.0 crate: an external
//! consumer's exhaustive struct literal of `Assignment` must keep compiling.
//! (`ExperimentData` and `Exposure` gained wire fields in 0.2.0, and
//! `ExperimentData` the switchback fields in 0.3.0; see the
//! CHANGELOG.)

use std::collections::HashMap;

use absmartly::Assignment;

#[test]
fn assignment_literal_from_0_1_0_compiles() {
    let assignment = Assignment {
        id: 1,
        iteration: 2,
        full_on_variant: 0,
        unit_type: Some("session_id".into()),
        variant: 1,
        overridden: false,
        assigned: true,
        exposed: false,
        eligible: true,
        full_on: false,
        custom: false,
        audience_mismatch: false,
        traffic_split: Some(vec![0.0, 1.0]),
        variables: Some(HashMap::new()),
        attrs_seq: 0,
    };
    assert_eq!(assignment.variant, 1);
}

/// The 0.3.0 migration from the CHANGELOG: an `ExperimentData` literal ends
/// with `..Default::default()`, and a pattern with `..`, so the switchback
/// fields default to `None`.
#[test]
fn experiment_data_migration_from_0_2_0_compiles() {
    use absmartly::ExperimentData;

    let experiment = ExperimentData {
        id: 1,
        name: "exp_test".into(),
        unit_type: Some("session_id".into()),
        ..Default::default()
    };
    let ExperimentData {
        id,
        name,
        unit_type,
        randomization_type,
        switchback_clusters,
        ..
    } = &experiment;
    assert_eq!((*id, name.as_str()), (1, "exp_test"));
    assert_eq!(unit_type.as_deref(), Some("session_id"));
    assert!(randomization_type.is_none() && switchback_clusters.is_none());
}
