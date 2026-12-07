use std::{
    fs::OpenOptions,
    sync::{Arc, Barrier},
};

use filmcraft_vcs::{CommitOptions, SaveOptions, VcsError, WorktreeHead};

use crate::{checkpoint, new_repo, rename_project};

#[test]
fn independent_checkouts_respect_dirty_guards_and_branch_ownership() {
    let (_temp, repo, initial) = new_repo();
    repo.create_branch("agent", initial.id).unwrap();
    repo.create_branch("spare", initial.id).unwrap();
    let attached = |branch: &str| WorktreeHead::Attached { branch: branch.into() };
    assert!(matches!(repo.create_worktree("duplicate", attached("main")), Err(VcsError::BranchCheckedOut { .. })));
    assert!(matches!(repo.create_worktree("com1", attached("agent")), Err(VcsError::InvalidName { .. })));
    repo.create_worktree("agent", attached("agent")).unwrap();

    let main = checkpoint(&repo, "main", "Human");
    assert_eq!(repo.load_working("agent").unwrap().0.name, "Initial");
    rename_project(&repo, "agent", "Agent");
    assert_eq!(repo.load_working("main").unwrap().0.name, "Human");
    assert!(matches!(repo.switch_branch("agent", "main", true), Err(VcsError::BranchCheckedOut { .. })));
    assert!(matches!(repo.switch_branch("agent", "spare", false), Err(VcsError::DirtyWorktree { .. })));
    assert!(matches!(repo.remove_worktree("agent", false), Err(VcsError::DirtyWorktree { .. })));
    let agent = repo.commit("agent", CommitOptions::default()).unwrap();
    assert_eq!(repo.resolve_branch("main").unwrap(), main.id);
    assert_eq!(repo.resolve_branch("agent").unwrap(), agent.id);
    repo.switch_branch("agent", "spare", false).unwrap();
    assert_eq!(repo.load_working("agent").unwrap().0.name, "Initial");

    repo.checkout_commit("agent", agent.id, false).unwrap();
    let detached = checkpoint(&repo, "agent", "Detached");
    assert_eq!(repo.resolve_branch("agent").unwrap(), agent.id);
    assert_eq!(repo.worktree_status("agent").unwrap().head, WorktreeHead::Detached { commit: detached.id });
    rename_project(&repo, "agent", "Discard me");
    repo.discard_changes("agent").unwrap();
    assert_eq!(repo.load_working("agent").unwrap().0.name, "Detached");
    repo.remove_worktree("agent", false).unwrap();
    repo.remove_worktree("main", false).unwrap();
    assert!(repo.list_worktrees().unwrap().is_empty());
    repo.create_worktree("main", attached("main")).unwrap();
    assert_eq!(repo.load_working("main").unwrap().0.name, "Human");
}

#[test]
fn two_saves_using_the_same_revision_cannot_overwrite_each_other() {
    let (_temp, repo, initial) = new_repo();
    let (project, expected_revision, _) = repo.load_working("main").unwrap();
    let gate = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["Agent A", "Agent B"]
        .into_iter()
        .map(|name| {
            let mut candidate = project.clone();
            candidate.name = name.into();
            let gate = Arc::clone(&gate);
            let repo = repo.clone();
            std::thread::spawn(move || {
                gate.wait();
                (name, repo.save_working("main", &candidate, SaveOptions { expected_revision }))
            })
        })
        .collect();
    let outcomes: Vec<_> = handles.into_iter().map(|thread| thread.join().unwrap()).collect();
    let (winner, _) = outcomes.iter().find(|(_, result)| result.is_ok()).unwrap();
    assert_eq!(outcomes.iter().filter(|(_, result)| result.is_ok()).count(), 1);
    assert!(outcomes.iter().any(|(_, result)| matches!(result, Err(VcsError::Busy { .. } | VcsError::StaleRevision { .. }))));
    assert_eq!(repo.load_working("main").unwrap().0.name, *winner);
    assert!(matches!(repo.save_working("main", &project, SaveOptions { expected_revision }), Err(VcsError::StaleRevision { .. })));
    assert!(matches!(
        repo.commit("main", CommitOptions { expected_revision: Some(expected_revision), ..Default::default() }),
        Err(VcsError::StaleRevision { .. })
    ));
    let newer = repo.commit("main", CommitOptions { expected_head: Some(initial.id), ..Default::default() }).unwrap();
    assert!(matches!(repo.commit("main", CommitOptions { expected_head: Some(initial.id), ..Default::default() }), Err(VcsError::StaleHead { .. })));
    assert_eq!(repo.resolve_branch("main").unwrap(), newer.id);
}

#[test]
fn holding_one_worktree_lock_blocks_gc_and_leaves_other_worktrees_usable() {
    let (_temp, repo, initial) = new_repo();
    repo.create_worktree("other", WorktreeHead::Detached { commit: initial.id }).unwrap();
    let file = OpenOptions::new().read(true).write(true).open(repo.root().join("worktrees/main/.lock")).unwrap();
    file.try_lock().unwrap();
    assert!(matches!(repo.load_working("main"), Err(VcsError::Busy { .. })));
    assert!(matches!(repo.remove_worktree("main", true), Err(VcsError::Busy { .. })));
    assert!(matches!(repo.gc(), Err(VcsError::Busy { .. })));
    assert_eq!(repo.load_working("other").unwrap().0.name, "Initial");
    drop(file);
    assert!(repo.verify().is_ok());
}
