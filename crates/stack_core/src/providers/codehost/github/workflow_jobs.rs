//! The jobs a workflow file declares, for those a live run has not created
//! yet: GitHub only lists a job once it can start.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::providers::codehost::logic::workflow_yaml::{
    block_under, entry, find, inline_list, list_item, significant_lines, unquote, Line,
};
use crate::providers::codehost::model::pipelines::{
    CodePipelineJob, CodePipelineJobHold, CodePipelineRun, CodePipelineStatus,
};

/// Workflow files remembered.
const MAX_FILES: usize = 32;
/// Where an expression starts in a name.
const EXPRESSION: &str = "${{";

/// `jobs.<id>` of a workflow file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkflowJob {
    id: String,
    /// `name:`, with its expressions.
    name: Option<String>,
    /// The ids of the jobs it runs after.
    needs: Vec<String>,
}

impl WorkflowJob {
    /// What GitHub calls its runs.
    fn run_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    /// [`Self::run_name`] up to its first expression ("Test ${{ matrix.os }}"
    /// is "Test"); the id when nothing is left.
    fn literal_name(&self) -> &str {
        match self.run_name().split_once(EXPRESSION) {
            None => self.run_name(),
            Some((prefix, _)) if prefix.trim().is_empty() => &self.id,
            Some((prefix, _)) => prefix.trim(),
        }
    }
}

// MARK: - Parsing

/// The jobs of a workflow file, in its order. `None` for anything this small
/// reader does not follow (tabs, flow mappings, anchors, odd indentation): the
/// run then shows only the jobs GitHub listed.
pub(super) fn parse(yaml: &str) -> Option<Vec<WorkflowJob>> {
    let lines = significant_lines(yaml)?;
    let (index, jobs_entry) = find(&lines, 0, &["jobs"])?;
    if !jobs_entry.value.is_empty() {
        return None;
    }
    let block = block_under(&lines, index, 0);
    let indent = block.first()?.indent;
    let mut jobs = Vec::new();
    let mut at = 0;
    while let Some(line) = block.get(at) {
        let job = entry(line.text)
            .filter(|job| line.indent == indent && job.value.is_empty() && is_job_id(&job.key))?;
        let body = block_under(block, at, indent);
        jobs.push(parse_job(job.key, body)?);
        at += 1 + body.len();
    }
    (!jobs.is_empty()).then_some(jobs)
}

fn parse_job(id: String, body: &[Line<'_>]) -> Option<WorkflowJob> {
    let mut job = WorkflowJob {
        id,
        name: None,
        needs: Vec::new(),
    };
    let Some(indent) = body.first().map(|line| line.indent) else {
        return Some(job);
    };
    let mut at = 0;
    while let Some(line) = body.get(at) {
        let field = entry(line.text).filter(|_| line.indent == indent)?;
        if field.key.starts_with("<<") || field.is_reference() {
            return None;
        }
        let opens_block = field.value.is_empty() || field.is_block_scalar();
        // The deeper lines, and the items of a list at the field's own
        // indentation.
        let under = body[at + 1..]
            .iter()
            .take_while(|line| {
                line.indent > indent || (line.indent == indent && line.text.starts_with('-'))
            })
            .count();
        let block = &body[at + 1..=at + under];
        if !opens_block && !block.is_empty() {
            return None;
        }
        match field.key.as_str() {
            "name" if !opens_block => job.name = Some(unquote(field.value)),
            "needs" if opens_block => {
                job.needs = block
                    .iter()
                    .map(|line| list_item(line.text))
                    .collect::<Option<Vec<_>>>()?;
                job.needs.retain(|need| !need.is_empty());
            }
            "needs" if field.value.starts_with('[') => job.needs = inline_list(field.value)?,
            "needs" => job.needs = vec![unquote(field.value)],
            _ => {}
        }
        at += 1 + under;
    }
    Some(job)
}

/// GitHub's rule: a letter or `_`, then letters, digits, `-` or `_`.
fn is_job_id(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

// MARK: - Merging

/// The jobs of a run in the order of its workflow file: each with the jobs
/// GitHub listed for it (several for a matrix or a reusable workflow), else a
/// placeholder. The listed ones that match nothing in the file come last.
pub(super) fn merge(
    listed: Vec<CodePipelineJob>,
    workflow: &[WorkflowJob],
    run: &CodePipelineRun,
) -> Vec<CodePipelineJob> {
    let mut by_owner: HashMap<&str, Vec<CodePipelineJob>> = HashMap::new();
    let mut unmatched = Vec::new();
    for job in listed {
        match owner(&job.name, workflow) {
            Some(owner) => by_owner.entry(&owner.id).or_default().push(job),
            None => unmatched.push(job),
        }
    }
    let mut merged = Vec::new();
    for job in workflow {
        match by_owner.remove(job.id.as_str()) {
            Some(jobs) => merged.extend(jobs),
            None => merged.push(placeholder(job, workflow, run)),
        }
    }
    merged.extend(unmatched);
    merged
}

/// The job of the file a listed job belongs to: by its exact name, then as a
/// run of a matrix ("build (ios, 18)") or of a reusable workflow
/// ("deploy / upload"), then by what comes before an expression in its name.
fn owner<'a>(name: &str, workflow: &'a [WorkflowJob]) -> Option<&'a WorkflowJob> {
    let is_run_of = |base: &str| {
        name.strip_prefix(base)
            .is_some_and(|rest| rest.starts_with(" (") || rest.starts_with(" / "))
    };
    let find = |matches: &dyn Fn(&WorkflowJob) -> bool| workflow.iter().find(|job| matches(job));
    find(&|job| job.run_name() == name || job.id == name)
        .or_else(|| find(&|job| is_run_of(job.run_name()) || is_run_of(&job.id)))
        .or_else(|| {
            find(&|job| {
                job.run_name().contains(EXPRESSION)
                    && job.literal_name() != job.id
                    && name.starts_with(job.literal_name())
            })
        })
}

/// What stands for a job GitHub has not created: it waits while the run is
/// live, and did not run once it is over.
fn placeholder(
    job: &WorkflowJob,
    workflow: &[WorkflowJob],
    run: &CodePipelineRun,
) -> CodePipelineJob {
    let waits_for: Vec<String> = job
        .needs
        .iter()
        .map(|need| {
            workflow
                .iter()
                .find(|other| other.id == *need)
                .map_or(need.as_str(), WorkflowJob::literal_name)
                .to_string()
        })
        .collect();
    let is_live = run.status.is_live();
    CodePipelineJob {
        id: format!("workflow.{}", job.id),
        run_id: run.id.clone(),
        name: job.literal_name().to_string(),
        stage: None,
        status: if is_live {
            CodePipelineStatus::Queued
        } else {
            CodePipelineStatus::Skipped
        },
        raw_status: if is_live { "waiting" } else { "not_run" }.to_string(),
        started_at_ms: None,
        finished_at_ms: None,
        web_url: run.web_url.clone(),
        steps: Vec::new(),
        allows_failure: false,
        hold: (is_live && !waits_for.is_empty()).then_some(CodePipelineJobHold::PreviousStage),
        waits_for,
        is_placeholder: true,
        attempt: None,
    }
}

// MARK: - Cache

/// The jobs of the workflow files read, by repository, path and commit: a file
/// at a commit never changes. One that could not be followed is remembered as
/// `None`, so it is not read again.
#[derive(Default)]
pub(super) struct WorkflowJobsCache(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    files: HashMap<String, Option<Vec<WorkflowJob>>>,
    /// Oldest first.
    order: VecDeque<String>,
}

impl WorkflowJobsCache {
    pub(super) fn get(&self, key: &str) -> Option<Option<Vec<WorkflowJob>>> {
        self.lock().files.get(key).cloned()
    }

    pub(super) fn put(&self, key: String, jobs: Option<Vec<WorkflowJob>>) {
        let mut entries = self.lock();
        if entries.files.insert(key.clone(), jobs).is_none() {
            entries.order.push_back(key);
        }
        while entries.order.len() > MAX_FILES {
            if let Some(oldest) = entries.order.pop_front() {
                entries.files.remove(&oldest);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        // At worst a panic left one file more or less: only a cache.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "workflow_jobs_tests.rs"]
mod tests;
