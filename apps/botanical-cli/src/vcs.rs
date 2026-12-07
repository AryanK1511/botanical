//! Git-like arguments translated to the shared engine commands.

use serde_json::{Value, json};

use crate::{Backend, args::Args, fail, print, usage};

pub(crate) const SUBCOMMANDS: &[&str] =
    &["init", "status", "commit", "log", "branch", "worktree", "diff", "merge", "conflicts", "resolve", "discard", "export-checkpoint", "verify", "gc"];

pub(crate) async fn dispatch(a: &Args, command: &str) {
    check_args(a, command);
    let (id, mut params) = mapping(a, command);
    for (option, key) in [("--repo", "repo"), ("--worktree", "worktree"), ("--message", "message"), ("--author", "author")] {
        if let Some(value) = a.opt(option)
            && params[key].is_null()
        {
            params[key] = json!(value);
        }
    }
    if a.opt("--bridge").is_some() {
        for key in ["repo", "path", "previewsDir"] {
            if let Some(path) = params[key].as_str() {
                params[key] = json!(crate::absolute(path));
            }
        }
        if command == "init"
            && let Some(path) = params["from"].as_str()
        {
            params["from"] = json!(crate::absolute(path));
        }
    }
    let mut backend = Backend::open_with(a, command != "init");
    let result = backend.exec(id, params).await.unwrap_or_else(|e| fail(e));
    if a.flag("--text") {
        print_text(&result);
    } else {
        print(a, &result);
    }
    if id == "vcs.merge" && result["status"] == "conflicts" {
        std::process::exit(1);
    }
}

fn check_args(a: &Args, command: &str) {
    let (positions, extra): (usize, &[&str]) = match command {
        "init" => (2, &["--from", "--branch"]),
        "commit" => (1, &["--allow-empty"]),
        "log" => (2, &["--rev", "--limit"]),
        "branch" => (
            match a.pos(1) {
                Some("rename") => 4,
                Some("create" | "delete" | "switch") => 3,
                _ => 2,
            },
            &["--at", "--switch", "--force"],
        ),
        "worktree" => (
            match a.pos(1) {
                Some("add" | "remove" | "switch") => 3,
                _ => 2,
            },
            &["--branch", "--create-branch", "--rev", "--detach", "--force"],
        ),
        "diff" => (3, &["--from", "--to", "--previews", "--max-width", "--max-previews", "--no-side-by-side", "--no-captions", "--skip-identical"]),
        "merge" => (if a.flag("--continue") || a.flag("--abort") { 1 } else { 2 }, &["--continue", "--abort", "--no-ff", "--no-commit", "--dry-run"]),
        "conflicts" => (1, &["--open"]),
        "resolve" => (2, &["--id", "--all", "--strategy", "--note", "--current", "--incoming", "--both", "--working", "--ours", "--theirs", "--manual"]),
        "export-checkpoint" => (2, &["--rev", "--copy-artifacts"]),
        _ => (1, &[]),
    };
    if a.positionals.len() > positions {
        usage(format!("too many arguments for {command}"));
    }
    let mut allowed = vec!["--repo", "--worktree", "--project", "--bridge", "--demo", "--data-dir", "--compact", "--text", "--author", "--message"];
    allowed.extend_from_slice(extra);
    if let Some(option) = a.unknown_opt(&allowed) {
        usage(format!("unknown {command} option {option:?}"));
    }
    if let Some(option) = crate::args::VALUED.iter().find(|option| a.flag(option) && a.opt(option).is_none()) {
        usage(format!("{option} requires a value"));
    }
}

fn print_text(result: &Value) {
    if let Some(summary) = result["summary"].as_str() {
        outln!("{summary}");
        if let Some(conflicts) = result["conflicts"].as_array() {
            for row in conflicts {
                print_conflict(row);
            }
        }
    } else if let Some(list) = result.as_array() {
        for row in list {
            if let Some(message) = row["message"].as_str() {
                outln!("{}  {message}", row["shortId"].as_str().unwrap_or_default());
            } else if row["resolutionChoices"].is_array() {
                print_conflict(row);
            } else if let Some(summary) = row["summary"].as_str() {
                outln!("{}  {summary}", row["id"].as_str().unwrap_or_default());
            } else if let Some(name) = row["name"].as_str() {
                outln!("{}  {name}", row["shortId"].as_str().unwrap_or_default());
            } else {
                outln!("{row}");
            }
        }
    } else if let Some(message) = result["message"].as_str() {
        outln!("{}  {message}", result["shortId"].as_str().unwrap_or_default());
    } else {
        outln!("{}", serde_json::to_string_pretty(result).unwrap_or_default());
    }
}

fn print_conflict(conflict: &Value) {
    outln!("{}  {}", conflict["id"].as_str().unwrap_or_default(), conflict["summary"].as_str().unwrap_or_default());
    for choice in conflict["resolutionChoices"].as_array().into_iter().flatten() {
        if let (Some(label), Some(strategy)) = (choice["label"].as_str(), choice["strategy"].as_str()) {
            outln!("  {label} (--{strategy})");
        }
    }
}

fn mapping(a: &Args, command: &str) -> (&'static str, Value) {
    let pos = |i, hint| a.pos(i).unwrap_or_else(|| usage(hint));
    let number = |option| a.opt(option).map(|value| value.parse::<u64>().unwrap_or_else(|_| usage(format!("{option} requires a non-negative integer"))));
    let force = a.flag("--force");
    match command {
        "init" => ("vcs.init", json!({"path":pos(1, "init <repo-dir>"),"from":a.opt("--from"),"branch":a.opt("--branch")})),
        "status" => ("vcs.status", json!({})),
        "commit" => {
            ("vcs.commit", json!({"message":a.opt("--message").unwrap_or_else(|| usage("commit --message <message>")), "allowEmpty":a.flag("--allow-empty")}))
        }
        "log" => ("vcs.log", json!({"rev":a.opt("--rev").or_else(|| a.pos(1)), "limit":number("--limit")})),
        "branch" => match a.pos(1).unwrap_or("list") {
            "list" => ("vcs.branch.list", json!({})),
            "create" => ("vcs.branch.create", json!({"name":pos(2, "branch create <name>"), "at":a.opt("--at"), "switch":a.flag("--switch")})),
            "delete" => ("vcs.branch.delete", json!({"name":pos(2, "branch delete <name>"), "force":force})),
            "rename" => ("vcs.branch.rename", json!({"old":pos(2, "branch rename <old> <new>"), "new":pos(3, "branch rename <old> <new>")})),
            "switch" => ("vcs.switch", json!({"branch":pos(2, "branch switch <name>"), "force":force})),
            other => usage(format!("unknown branch action {other:?}")),
        },
        "worktree" => match a.pos(1).unwrap_or("list") {
            "list" => ("vcs.worktree.list", json!({})),
            "add" => (
                "vcs.worktree.add",
                json!({"id":pos(2, "worktree add <id>"), "branch":a.opt("--branch"), "rev":a.opt("--rev"), "createBranch":a.opt("--create-branch")}),
            ),
            "remove" => ("vcs.worktree.remove", json!({"id":pos(2, "worktree remove <id>"), "force":force})),
            "switch" if a.flag("--detach") || a.opt("--rev").is_some() => {
                ("vcs.switch", json!({"rev":a.opt("--rev").unwrap_or_else(|| pos(2, "worktree switch <ref> --detach")), "detach":true, "force":force}))
            }
            "switch" => ("vcs.open", json!({"worktree":pos(2, "worktree switch <id>"), "force":force})),
            other => usage(format!("unknown worktree action {other:?}")),
        },
        "diff" => (
            "vcs.diff",
            json!({
                "from":a.opt("--from").or_else(|| a.pos(1)), "to":a.opt("--to").or_else(|| a.pos(2)), "previewsDir":a.opt("--previews"),
                "maxWidth":number("--max-width"), "maxPreviews":number("--max-previews"), "sideBySide":!a.flag("--no-side-by-side"),
                "includeCaptions":!a.flag("--no-captions"), "skipIdentical":a.flag("--skip-identical")
            }),
        ),
        "merge" if a.flag("--abort") && a.flag("--continue") => usage("choose one of merge --abort and merge --continue"),
        "merge" if a.flag("--abort") => ("vcs.merge.abort", json!({})),
        "merge" if a.flag("--continue") => ("vcs.merge.continue", json!({})),
        "merge" => (
            "vcs.merge",
            json!({
                "source":pos(1, "merge <source>"), "noFastForward":a.flag("--no-ff"), "noCommit":a.flag("--no-commit"), "dryRun":a.flag("--dry-run")
            }),
        ),
        "conflicts" => ("vcs.conflicts", json!({"onlyOpen":a.flag("--open")})),
        "resolve" => {
            let shorthand =
                ["current", "incoming", "both", "working", "ours", "theirs", "manual"].into_iter().filter(|s| a.flag(&format!("--{s}"))).collect::<Vec<_>>();
            let strategy = match (a.opt("--strategy"), shorthand.as_slice()) {
                (Some(value), []) => value,
                (None, [value]) => value,
                _ => usage("resolve <conflict-id> --strategy <current|incoming|both|working>"),
            };
            let strategy = serde_json::from_value::<filmcraft_vcs::ResolutionStrategy>(json!(strategy))
                .unwrap_or_else(|_| usage(format!("unknown strategy {strategy:?}. Use current, incoming, both, or working.")));
            let id = a.opt("--id").or_else(|| a.pos(1));
            let all = a.flag("--all");
            if id.is_some() == all {
                usage("resolve requires either a conflict ID or --all");
            }
            ("vcs.resolve", json!({"id":id, "all":all, "strategy":strategy, "note":a.opt("--note")}))
        }
        "discard" => ("vcs.discard", json!({})),
        "export-checkpoint" => {
            ("vcs.export", json!({"path":pos(1, "export-checkpoint <out.botproj>"), "rev":a.opt("--rev"), "copyArtifacts":a.flag("--copy-artifacts")}))
        }
        "verify" => ("vcs.verify", json!({})),
        "gc" => ("vcs.gc", json!({})),
        _ => usage(format!("unknown version control command {command:?}")),
    }
}
