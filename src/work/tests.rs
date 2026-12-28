use super::*;
use crate::artifacts::ArtifactReference;
use crate::github::{PullHead, PullObservation};

struct Fixture {
    store: Store,
    dir: tempfile::TempDir,
    first: String,
    second: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let workstream = store.create_workstream(&project.id, "W").unwrap();
    let mut run = || {
        store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap()
            .id
    };
    let (first, second) = (run(), run());
    Fixture {
        store,
        dir,
        first,
        second,
    }
}

fn branch(name: &str) -> BTreeSet<Target> {
    targets("Owner/Repo", Some(name), None).unwrap()
}

fn pull(number: u64) -> BTreeSet<Target> {
    targets("owner/repo", None, Some(number)).unwrap()
}

fn runs_of(item: &WorkItem) -> Vec<(&str, Vec<EvidenceKind>)> {
    item.runs
        .iter()
        .map(|r| {
            (
                r.run_id.as_str(),
                r.evidence.iter().map(|e| e.kind).collect(),
            )
        })
        .collect()
}

/// The run reports PR `number`, which GitHub then shows with `head` as its branch.
fn report_pull(store: &mut Store, run: &str, number: u64, head: &str, state: &str) {
    let artifact = store
        .report_artifact(
            run,
            &format!("pr-{number}"),
            ArtifactReference::Url {
                url: format!("https://github.com/owner/repo/pull/{number}"),
            },
            None,
            "",
            false,
        )
        .unwrap();
    let record = store
        .data
        .artifact_data
        .artifacts
        .iter_mut()
        .find(|a| a.id == artifact.id)
        .unwrap();
    record.github = Some(PullObservation {
        state: state.into(),
        author: "owner".into(),
        head_sha: "abc".into(),
        head: Some(PullHead {
            repository: "owner/repo".into(),
            branch: head.into(),
        }),
        requested_reviewers: Default::default(),
        changes_requested_reviews: Default::default(),
        failing_required_checks: Default::default(),
        pending_required_checks: Default::default(),
        approved_reviews: Default::default(),
        required_checks_known: true,
        check_access_error: false,
        observable_required_checks: Default::default(),
        check_baseline: Default::default(),
    });
}

#[test]
fn a_second_claim_sees_the_first_and_an_empty_answer_has_no_runs() {
    let mut f = fixture();
    let asked = branch("refs/heads/fix");
    let nobody = f.store.work(&f.second, &asked, WorkIntent::Check).unwrap();
    assert!(nobody.runs.is_empty());
    f.store.work(&f.first, &asked, WorkIntent::Claim).unwrap();
    let both = f
        .store
        .work(&f.second, &branch("fix"), WorkIntent::Claim)
        .unwrap();
    let ids: BTreeSet<&str> = both.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(ids, BTreeSet::from([f.first.as_str(), f.second.as_str()]));
}

#[test]
fn a_branch_push_and_its_open_pull_request_are_one_target() {
    let mut f = fixture();
    f.store
        .report_push(&f.first, "push", "owner/repo", "refs/heads/fix", None)
        .unwrap();
    report_pull(&mut f.store, &f.second, 7, "fix", "open");
    for asked in [branch("fix"), pull(7)] {
        let item = f.store.work(&f.first, &asked, WorkIntent::Check).unwrap();
        let found: BTreeMap<_, _> = runs_of(&item).into_iter().collect();
        assert_eq!(found[f.first.as_str()], [EvidenceKind::Pushed]);
        assert_eq!(
            found[f.second.as_str()],
            [EvidenceKind::ReportedPullRequest]
        );
        assert!(!unlinked(&f.store.data, &asked));
    }
}

#[test]
fn a_merged_pull_request_no_longer_answers_for_its_branch() {
    let mut f = fixture();
    report_pull(&mut f.store, &f.first, 7, "fix", "merged");
    let item = f
        .store
        .work(&f.second, &branch("fix"), WorkIntent::Check)
        .unwrap();
    assert!(item.runs.is_empty());
    assert!(unlinked(&f.store.data, &branch("fix")));
}

#[test]
fn a_claim_naming_both_links_them_before_github_is_observed() {
    let mut f = fixture();
    let both = targets("owner/repo", Some("fix"), Some(7)).unwrap();
    f.store.work(&f.first, &both, WorkIntent::Claim).unwrap();
    for asked in [branch("fix"), pull(7)] {
        let item = f.store.work(&f.second, &asked, WorkIntent::Check).unwrap();
        assert_eq!(item.runs.len(), 1);
    }
}

#[test]
fn releasing_under_the_pull_request_drops_a_branch_claim() {
    let mut f = fixture();
    report_pull(&mut f.store, &f.second, 7, "fix", "open");
    f.store
        .work(&f.first, &branch("fix"), WorkIntent::Claim)
        .unwrap();
    f.store
        .work(&f.first, &pull(7), WorkIntent::Release)
        .unwrap();
    assert!(f.store.data.work_claims.is_empty());
}

#[test]
fn claims_end_when_the_run_exits_and_stay_ended_after_a_restart_and_resume() {
    let mut f = fixture();
    let asked = branch("fix");
    f.store.work(&f.first, &asked, WorkIntent::Claim).unwrap();
    drop(f.store);
    let mut store = Store::open(f.dir.path().join("state.json")).unwrap();
    assert_eq!(store.data.work_claims.len(), 1);
    store
        .update_run(&f.first, |r| r.exited_ms = Some(1))
        .unwrap();
    assert!(store.data.work_claims.is_empty());
    assert!(store.work(&f.first, &asked, WorkIntent::Claim).is_err());
    store.update_run(&f.first, |r| r.exited_ms = None).unwrap();
    let item = store.work(&f.second, &asked, WorkIntent::Check).unwrap();
    assert!(item.runs.is_empty());
}

#[test]
fn a_failed_save_records_no_claim() {
    let mut f = fixture();
    std::fs::create_dir(f.dir.path().join("state.json.tmp")).unwrap();
    assert!(f
        .store
        .work(&f.first, &branch("fix"), WorkIntent::Claim)
        .is_err());
    assert!(f.store.data.work_claims.is_empty());
}

#[test]
fn targets_need_a_repository_and_a_branch_or_pull_request() {
    assert!(targets("owner/repo", None, None).is_err());
    assert!(targets("repo", Some("fix"), None).is_err());
    assert!(targets("owner/repo", Some("refs/tags/v1"), None).is_err());
    assert!(targets("owner/repo", None, Some(0)).is_err());
    assert!(targets("owner/repo", Some("a..b"), None).is_err());
}

#[test]
fn releasing_a_merged_pull_request_still_drops_the_branch_claim() {
    let mut f = fixture();
    report_pull(&mut f.store, &f.second, 7, "fix", "merged");
    f.store
        .work(&f.first, &branch("fix"), WorkIntent::Claim)
        .unwrap();
    f.store
        .work(&f.first, &pull(7), WorkIntent::Release)
        .unwrap();
    assert!(f.store.data.work_claims.is_empty());
}

#[test]
fn a_claimed_branch_that_is_not_the_pull_request_head_is_not_linked_to_it() {
    let mut f = fixture();
    report_pull(&mut f.store, &f.second, 7, "fix", "open");
    let wrong = targets("owner/repo", Some("main"), Some(7)).unwrap();
    f.store.work(&f.first, &wrong, WorkIntent::Claim).unwrap();
    f.store
        .report_push(&f.second, "push", "owner/repo", "refs/heads/main", None)
        .unwrap();
    let item = f.store.work(&f.first, &pull(7), WorkIntent::Check).unwrap();
    let found: BTreeMap<_, _> = runs_of(&item).into_iter().collect();
    assert_eq!(
        found[f.second.as_str()],
        [EvidenceKind::ReportedPullRequest]
    );
}
