use super::*;
use crate::providers::codehost::logic::runs::{code_run_overview, CodeJobState};
use crate::providers::codehost::model::pipelines::testing::{job, run};

fn workflow_job(id: &str, name: Option<&str>, needs: &[&str]) -> WorkflowJob {
    WorkflowJob {
        id: id.into(),
        name: name.map(Into::into),
        needs: needs.iter().map(ToString::to_string).collect(),
    }
}

fn workflow() -> Vec<WorkflowJob> {
    vec![
        workflow_job("build", None, &[]),
        workflow_job("test", Some("Test"), &["build"]),
        workflow_job(
            "deploy",
            Some("Deploy ${{ inputs.env }}"),
            &["build", "test"],
        ),
        workflow_job("notify", Some("Notify"), &[]),
    ]
}

#[test]
fn a_simple_workflow() {
    let jobs = parse(
        "name: CI
on:
  push:
    branches: [main]
jobs:
  build:
    runs-on: macos-15
    steps:
      - uses: actions/checkout@v4
      - run: just build
  test:
    name: Unit tests
    needs: build
    runs-on: macos-15
env:
  A: b
",
    );
    assert_eq!(
        jobs.unwrap(),
        [
            workflow_job("build", None, &[]),
            workflow_job("test", Some("Unit tests"), &["build"]),
        ]
    );
}

#[test]
fn needs_as_an_inline_a_block_and_a_compact_list() {
    let jobs = parse(
        "jobs:
  a:
    runs-on: ubuntu-latest
  c:
    needs: [a, \"b\"]
  d:
    needs:
      - a
      - 'c'
  e:
    needs:
    - d
    steps:
      - run: echo hi
",
    )
    .unwrap();
    let needs: Vec<_> = jobs.iter().map(|job| job.needs.clone()).collect();
    assert_eq!(needs[1], ["a", "b"]);
    assert_eq!(needs[2], ["a", "c"]);
    assert_eq!(needs[3], ["d"]);
}

#[test]
fn comments_quoted_names_matrices_and_conditions() {
    let jobs = parse(
        "# CI for every platform
on: [push] # comment after a value
jobs: # the jobs
  # a comment line inside jobs
  ui-tests:
    name: \"UI tests: ${{ matrix.device }}\"   # quoted, with a colon
    strategy:
      fail-fast: false
      matrix:
        device: [phone, tablet]
    if: github.event_name == 'push'
  'deploy_app':
    name: 'Ship it # not a comment'
    needs: ui-tests
    if: >-
      github.ref == 'refs/heads/main'
    environment: production
",
    )
    .unwrap();
    assert_eq!(jobs[0].run_name(), "UI tests: ${{ matrix.device }}");
    assert_eq!(jobs[0].literal_name(), "UI tests:");
    assert_eq!(
        jobs[1],
        workflow_job("deploy_app", Some("Ship it # not a comment"), &["ui-tests"])
    );
}

#[test]
fn a_flow_strategy_and_windows_line_ends() {
    let jobs = parse(
        "jobs:\r\n  build:\r\n    strategy: { matrix: { os: [a, b] } }\r\n    runs-on: x\r\n",
    );
    assert_eq!(jobs.unwrap(), [workflow_job("build", None, &[])]);
}

#[test]
fn what_it_does_not_follow_has_no_jobs() {
    for (label, yaml) in [
        ("empty", ""),
        ("no jobs", "name: CI\non: push\n"),
        ("empty jobs", "jobs:\nname: CI\n"),
        ("flow jobs", "jobs: { build: { runs-on: x } }\n"),
        ("tabs", "jobs:\n\tbuild:\n\t\truns-on: x\n"),
        ("a job with a value", "jobs:\n  build: x\n"),
        (
            "odd indentation",
            "jobs:\n    build:\n      runs-on: x\n  test:\n    runs-on: x\n",
        ),
        ("a bad job id", "jobs:\n  1build:\n    runs-on: x\n"),
        ("an anchor merge", "jobs:\n  build:\n    <<: *defaults\n"),
        ("an unclosed list", "jobs:\n  b:\n    needs: [a, c\n"),
        ("an item without a field", "jobs:\n  b:\n    - a\n"),
        ("binary", "\u{0}\u{1}jobs"),
    ] {
        assert_eq!(parse(yaml), None, "{label}");
    }
}

/// Every prefix and every single deletion of a workflow: no panic.
#[test]
fn a_damaged_file_never_panics() {
    let yaml =
        "jobs:\n  a:\n    name: 'x ${{ é }}'\n    needs:\n    - \"b\"\n  b:\n    needs: [a]\n";
    for (at, character) in yaml.char_indices() {
        let _ = parse(&yaml[..at]);
        let _ = parse(&format!(
            "{}{}",
            &yaml[..at],
            &yaml[at + character.len_utf8()..]
        ));
    }
}

#[test]
fn listed_jobs_keep_the_order_of_the_file_and_missing_ones_wait() {
    let live = run("77", CodePipelineStatus::Running);
    let merged = merge(
        vec![
            job("2", "Test (phone)", CodePipelineStatus::Running),
            job("1", "build", CodePipelineStatus::Succeeded),
            job("3", "Test (tablet)", CodePipelineStatus::Queued),
            job("9", "Dynamic job", CodePipelineStatus::Running),
        ],
        &workflow(),
        &live,
    );
    let ids: Vec<_> = merged.iter().map(|job| job.id.as_str()).collect();
    assert_eq!(
        ids,
        ["1", "2", "3", "workflow.deploy", "workflow.notify", "9"]
    );
    let deploy = &merged[3];
    assert_eq!(deploy.name, "Deploy");
    assert_eq!(deploy.run_id, "77");
    assert_eq!(deploy.status, CodePipelineStatus::Queued);
    assert_eq!(deploy.hold, Some(CodePipelineJobHold::PreviousStage));
    assert_eq!(deploy.waits_for, ["build", "Test"]);
    assert!(deploy.is_placeholder);
    assert_eq!(merged[4].hold, None, "it needs nothing");
}

#[test]
fn a_reusable_workflow_and_an_expression_match_their_job() {
    let workflow = workflow();
    let owner = |name| owner(name, &workflow).map(|job| job.id.as_str());
    assert_eq!(owner("Deploy production / upload"), Some("deploy"));
    assert_eq!(owner("build / compile"), Some("build"));
    assert_eq!(owner("builder"), None);
}

#[test]
fn the_missing_jobs_of_a_finished_run_did_not_run() {
    let failed = run("77", CodePipelineStatus::Failed);
    let merged = merge(
        vec![job("1", "build", CodePipelineStatus::Failed)],
        &workflow(),
        &failed,
    );
    assert_eq!(merged[1].status, CodePipelineStatus::Skipped);
    assert_eq!(merged[1].hold, None);
    let overview = code_run_overview(failed, merged);
    let states: Vec<_> = overview
        .stages
        .iter()
        .flat_map(|stage| &stage.jobs)
        .map(|job| job.state)
        .collect();
    assert!(states.contains(&CodeJobState::NotRun), "{states:?}");
}

#[test]
fn the_cache_forgets_the_oldest_file() {
    let cache = WorkflowJobsCache::default();
    for index in 0..=MAX_FILES {
        cache.put(index.to_string(), None);
    }
    assert_eq!(cache.get("0"), None);
    assert_eq!(cache.get("1"), Some(None));
    cache.put("1".into(), Some(workflow()));
    assert_eq!(cache.get("1"), Some(Some(workflow())));
    assert_eq!(cache.get("2"), Some(None), "a rewrite takes no place");
}
