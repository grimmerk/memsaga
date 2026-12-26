//! Behaviour tests: run the real `memsaga` binary against fake Claude config
//! directories in a temp dir, feed it hook JSON on stdin, and inspect the git
//! repo it produces. Nothing here looks at implementation details; the same
//! cases can be run against any implementation that keeps the CLI contract.

use assert_cmd::Command;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tempfile::TempDir;

struct Fx {
    _tmp: TempDir,
    claude: PathBuf,
    work: PathBuf,
    repo: PathBuf,
    cfg: PathBuf,
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

fn fixture(granularity: &str, extra_toml: &str) -> Fx {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let claude = home.join(".claude");
    let work = home.join(".claude-work");
    let repo = tmp.path().join("repo");
    // main account: allowlisted content
    write(&claude.join("CLAUDE.md"), "# global\n");
    write(&claude.join("skills/foo/SKILL.md"), "skill\n");
    write(
        &claude.join("projects/-h-git-a/memory/MEMORY.md"),
        "- idx\n",
    );
    write(&claude.join("projects/-h-git-a/memory/one.md"), "fact\n");
    write(
        &claude.join("history.jsonl"),
        "{\"display\":\"x\",\"project\":\"/h/git/a\",\"timestamp\":1}\n",
    );
    fs::create_dir_all(claude.join("projects/-h-git-b/memory")).unwrap(); // empty: skipped
                                                                          // noise that must never be mirrored
    write(&claude.join("settings.json"), "{\"a\":1}\n");
    write(
        &claude.join("projects/-h-git-a/sess.jsonl"),
        "{\"transcript\":true}\n",
    );
    write(&claude.join("file-history/s1/h@v1"), "big\n");
    write(&claude.join("plugins/p"), "plugin\n");
    write(&claude.join(".claude.json"), "{\"oauth\":\"SECRET\"}\n");
    write(&claude.join("hooks/x.sh"), "hook\n");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(claude.join("hooks/x.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    // second account: links to the anchor, own memory
    fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(claude.join("CLAUDE.md"), work.join("CLAUDE.md")).unwrap();
    std::os::unix::fs::symlink(claude.join("skills"), work.join("skills")).unwrap();
    write(&work.join("settings.json"), "{\"w\":1}\n");
    write(&work.join("projects/-h-git-a/memory/w.md"), "work fact\n");
    let cfg = tmp.path().join("config.toml");
    write(
        &cfg,
        &format!(
            "repo = \"{}\"\ngranularity = \"{granularity}\"\nreporter = true\n{}{extra_toml}\n[[roots]]\npath = \"{}\"\nlabel = \"claude\"\n[[roots]]\npath = \"{}\"\nlabel = \"claude-work\"\n",
            repo.display(),
            if extra_toml.contains("push_min_interval_secs") {
                ""
            } else {
                "push_min_interval_secs = 0\n"
            },
            claude.display(),
            work.display()
        ),
    );
    Fx {
        _tmp: tmp,
        claude,
        work,
        repo,
        cfg,
    }
}

fn cmd(fx: &Fx) -> Command {
    let mut c = Command::cargo_bin("memsaga").unwrap();
    c.env("MEMSAGA_CONFIG", &fx.cfg)
        .env("CLAUDE_CONFIG_DIR", &fx.claude)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t");
    c
}

fn run(fx: &Fx, args: &[&str]) -> String {
    let out = cmd(fx).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "memsaga {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn hook(fx: &Fx, json: &str) -> String {
    let out = cmd(fx).arg("hook").write_stdin(json).output().unwrap();
    assert!(
        out.status.success(),
        "hook exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn git(fx: &Fx, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&fx.repo)
        // The developer's own signing setup must not reach test commits.
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn commits(fx: &Fx) -> usize {
    git(fx, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap()
}

fn head_files(fx: &Fx) -> Vec<String> {
    git(fx, &["ls-tree", "-r", "--name-only", "HEAD"])
        .lines()
        .map(|s| s.to_string())
        .collect()
}

fn stop(session: &str) -> String {
    format!("{{\"hook_event_name\":\"Stop\",\"session_id\":\"{session}\",\"cwd\":\"/h/git/a\"}}")
}

fn post_tool_use(path: &Path, session: &str) -> String {
    format!(
        "{{\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Write\",\"tool_input\":{{\"file_path\":\"{}\"}},\"session_id\":\"{session}\",\"cwd\":\"/h/git/b\",\"agent_type\":\"Explore\"}}",
        path.display()
    )
}

#[test]
fn init_imports_allowlist_and_excludes_noise() {
    let fx = fixture("turn", "");
    let out = run(&fx, &["init", "--no-backfill"]);
    assert!(out.contains("import: committed"), "{out}");
    let files = head_files(&fx);
    for want in [
        "claude/CLAUDE.md",
        "claude/skills/foo/SKILL.md",
        "claude/memory/-h-git-a/MEMORY.md",
        "claude/memory/-h-git-a/one.md",
        "claude-work/memory/-h-git-a/w.md",
        "claude-work/CLAUDE.md",
        "claude-work/skills",
        "claude/hooks/x.sh",
        "index.md",
        "paths.json",
        ".gitattributes",
    ] {
        assert!(
            files.iter().any(|f| f == want),
            "missing {want} in {files:?}"
        );
    }
    for never in [
        "settings.json",
        "sess.jsonl",
        "file-history",
        "plugins/",
        ".claude.json",
        "-h-git-b",
    ] {
        assert!(
            !files.iter().any(|f| f.contains(never)),
            "noise {never} leaked: {files:?}"
        );
    }
    // symlinks are kept as symlinks and rewritten relative to the repo
    let link = fs::read_link(fx.repo.join("claude-work/CLAUDE.md")).unwrap();
    assert_eq!(link, PathBuf::from("../claude/CLAUDE.md"));
    let link = fs::read_link(fx.repo.join("claude-work/skills")).unwrap();
    assert_eq!(link, PathBuf::from("../claude/skills"));
    let paths: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.repo.join("paths.json")).unwrap()).unwrap();
    assert_eq!(paths["claude"]["-h-git-a"], "/h/git/a");
    assert_eq!(commits(&fx), 1);
}

#[test]
fn second_sweep_is_a_noop() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let out = run(&fx, &["sweep"]);
    assert!(out.contains("no changes"), "{out}");
    assert_eq!(commits(&fx), 1);
}

#[test]
fn out_of_scope_edit_is_ignored() {
    let fx = fixture("edit", "");
    run(&fx, &["init", "--no-backfill"]);
    fs::write(fx.claude.join("CLAUDE.md"), "# global\nmore\n").unwrap(); // dirty, but the hook is told about another file
    hook(&fx, &post_tool_use(Path::new("/h/git/a/src/foo.ts"), "s1"));
    assert_eq!(commits(&fx), 1);
    assert!(!fx.repo.join(".git/memsaga/dirty").exists());
}

#[test]
fn edit_granularity_commits_immediately_with_attribution() {
    let fx = fixture("edit", "");
    run(&fx, &["init", "--no-backfill"]);
    let f = fx.claude.join("projects/-h-git-a/memory/two.md");
    fs::write(&f, "second fact\n").unwrap();
    hook(&fx, &post_tool_use(&f, "1e82bad5-aaaa"));
    assert_eq!(commits(&fx), 2);
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    for want in [
        "PostToolUse: claude:memory:-h-git-a",
        "Event: PostToolUse",
        "Account: claude",
        "Session: 1e82bad5-aaaa",
        "Cwd: /h/git/b",
        "Agent: Explore",
    ] {
        assert!(msg.contains(want), "missing {want:?} in:\n{msg}");
    }
}

#[test]
fn turn_granularity_batches_a_turn_into_one_commit() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let a = fx.claude.join("projects/-h-git-a/memory/a.md");
    let b = fx.claude.join("projects/-h-git-a/memory/b.md");
    fs::write(&a, "aaa\n").unwrap();
    hook(&fx, &post_tool_use(&a, "s1"));
    fs::write(&b, "bbbb\n").unwrap();
    hook(&fx, &post_tool_use(&b, "s1"));
    assert_eq!(commits(&fx), 1, "no commit before Stop");
    assert!(fx.repo.join(".git/memsaga/dirty").exists());
    hook(&fx, &stop("s1"));
    assert_eq!(commits(&fx), 2, "exactly one commit at Stop");
    let files = git(&fx, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(
        files.contains("-h-git-a/a.md") && files.contains("-h-git-a/b.md"),
        "{files}"
    );
    assert!(!fx.repo.join(".git/memsaga/dirty").exists());
}

#[test]
fn bash_edits_and_deletions_are_caught_by_stop() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // an edit no hook saw (as a Bash heredoc would do)
    fs::write(
        fx.claude.join("projects/-h-git-a/memory/one.md"),
        "fact, revised\n",
    )
    .unwrap();
    hook(&fx, &stop("s2"));
    assert_eq!(commits(&fx), 2);
    // a deletion
    fs::remove_file(fx.claude.join("projects/-h-git-a/memory/one.md")).unwrap();
    hook(&fx, &stop("s2"));
    assert_eq!(commits(&fx), 3);
    assert!(!head_files(&fx)
        .iter()
        .any(|f| f.ends_with("-h-git-a/one.md")));
    let ns = git(&fx, &["show", "--name-status", "--format=", "HEAD"]);
    assert!(ns.starts_with('D'), "{ns}");
}

#[test]
fn concurrent_stop_hooks_lose_nothing() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let before = commits(&fx);
    let mut children = Vec::new();
    for i in 0..8 {
        let f = fx.claude.join(format!("projects/-h-git-a/memory/c{i}.md"));
        fs::write(&f, format!("fact {i}\n")).unwrap();
        let bin = assert_cmd::cargo::cargo_bin("memsaga");
        let mut child = std::process::Command::new(bin)
            .arg("hook")
            .env("MEMSAGA_CONFIG", &fx.cfg)
            .env("CLAUDE_CONFIG_DIR", &fx.claude)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stop(&format!("par-{i}")).as_bytes())
            .unwrap();
        children.push(child);
    }
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    let added = commits(&fx) - before;
    assert!((1..=8).contains(&added), "commits added: {added}");
    let files = head_files(&fx);
    for i in 0..8 {
        assert!(
            files
                .iter()
                .any(|f| f.ends_with(&format!("-h-git-a/c{i}.md"))),
            "c{i}.md missing"
        );
    }
    let log = fs::read_to_string(fx.repo.join(".git/memsaga/memsaga.log")).unwrap_or_default();
    assert!(!log.contains("error"), "errors logged:\n{log}");
}

#[test]
fn excludes_apply_to_names_and_projects() {
    let fx = fixture("turn", "exclude_projects = [\"-h-git-scratch*\"]\n");
    write(&fx.claude.join("CLAUDE.md.codev-bak-2026-07-10"), "old\n");
    write(&fx.claude.join("skills/foo/SKILL.md.codev-bak-x"), "old\n");
    write(&fx.claude.join("skills/.DS_Store"), "x");
    write(
        &fx.claude.join("projects/-h-git-scratch-1/memory/s.md"),
        "scratch\n",
    );
    run(&fx, &["init", "--no-backfill"]);
    let files = head_files(&fx);
    assert!(!files.iter().any(|f| f.contains("codev-bak")), "{files:?}");
    assert!(!files.iter().any(|f| f.contains(".DS_Store")), "{files:?}");
    assert!(
        !files.iter().any(|f| f.contains("-h-git-scratch-1")),
        "{files:?}"
    );
}

#[test]
fn default_scope_covers_claude_codes_user_directories() {
    // The exclusions before skills/.trash joined the defaults, so the first
    // import mirrors it as older versions did.
    let old_excludes = "exclude_paths = [\"skills/synced\"]\n";
    let fx = fixture("turn", old_excludes);
    // What Claude Code reads from a config directory besides CLAUDE.md and
    // skills (code.claude.com/docs/en/claude-directory).
    let user = [
        "keybindings.json",
        "commands/deploy.md",
        "agents/reviewer.md",
        "agent-memory/reviewer/MEMORY.md",
        "rules/style.md",
        "output-styles/terse.md",
        "themes/dusk.json",
        "workflows/release.js",
    ];
    for f in user {
        write(&fx.claude.join(f), "x\n");
    }
    // Where Claude Code moves synced skills the claude.ai sync removed.
    write(
        &fx.claude.join("skills/.trash/123-ab/docx/SKILL.md"),
        "vendor\n",
    );
    run(&fx, &["init", "--no-backfill"]);
    let files = head_files(&fx);
    for f in user {
        assert!(
            files.iter().any(|p| p == &format!("claude/{f}")),
            "{f} missing: {files:?}"
        );
    }
    assert!(
        files.iter().any(|f| f.contains("skills/.trash")),
        "{files:?}"
    );
    // With the defaults, the next sweep removes the copy already mirrored.
    let cfg = fs::read_to_string(&fx.cfg).unwrap();
    fs::write(&fx.cfg, cfg.replace(old_excludes, "")).unwrap();
    run(&fx, &["sweep"]);
    let files = head_files(&fx);
    assert!(
        !files.iter().any(|f| f.contains("skills/.trash")),
        "{files:?}"
    );
    assert!(files.iter().any(|f| f == "claude/agents/reviewer.md"));
}

#[test]
fn exclude_paths_prune_subtrees_and_outside_symlinks_become_absolute() {
    let fx = fixture("turn", "");
    // Claude Code's synced skills live under skills/synced: excluded by default.
    write(&fx.claude.join("skills/synced/docx/schema.xsd"), "<xsd/>");
    write(&fx.claude.join("skills/synced/docx/SKILL.md"), "vendor");
    // a skill that is a relative symlink out of the tree (~/.agents/skills/...)
    let agents = fx
        .claude
        .parent()
        .unwrap()
        .join(".agents/skills/agent-browser");
    write(&agents.join("SKILL.md"), "outside\n");
    std::os::unix::fs::symlink(
        "../../.agents/skills/agent-browser",
        fx.claude.join("skills/agent-browser"),
    )
    .unwrap();
    // and one that stays inside the tree
    std::os::unix::fs::symlink("foo", fx.claude.join("skills/foo-alias")).unwrap();
    run(&fx, &["init", "--no-backfill"]);
    let files = head_files(&fx);
    assert!(
        !files.iter().any(|f| f.contains("skills/synced")),
        "{files:?}"
    );
    let outside = fs::read_link(fx.repo.join("claude/skills/agent-browser")).unwrap();
    assert!(
        outside.is_absolute() && outside.ends_with(".agents/skills/agent-browser"),
        "{outside:?}"
    );
    assert!(
        fx.repo
            .join("claude/skills/agent-browser/SKILL.md")
            .exists(),
        "absolute link must resolve on this machine"
    );
    let inside = fs::read_link(fx.repo.join("claude/skills/foo-alias")).unwrap();
    assert_eq!(inside, PathBuf::from("foo"));
    // and the hook fast path treats the excluded subtree as out of scope
    fs::write(
        fx.claude.join("skills/synced/docx/SKILL.md"),
        "vendor update",
    )
    .unwrap();
    hook(
        &fx,
        &post_tool_use(&fx.claude.join("skills/synced/docx/SKILL.md"), "s9"),
    );
    assert!(
        !fx.repo.join(".git/memsaga/dirty").exists(),
        "excluded path must not mark dirty"
    );
}

#[test]
fn user_owned_paths_in_the_repo_are_committed_and_kept() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    write(
        &fx.repo.join("companion/webapp/docs/x.zh-tw.md"),
        "translation\n",
    );
    write(&fx.repo.join("manual/note.md"), "hand-written\n");
    hook(&fx, &stop("s3"));
    assert_eq!(commits(&fx), 2);
    let files = head_files(&fx);
    assert!(files
        .iter()
        .any(|f| f == "companion/webapp/docs/x.zh-tw.md"));
    assert!(files.iter().any(|f| f == "manual/note.md"));
    // a later sweep must not delete them
    run(&fx, &["sweep"]);
    assert!(fx.repo.join("companion/webapp/docs/x.zh-tw.md").exists());
    assert!(fx.repo.join("manual/note.md").exists());
}

#[test]
fn sweeps_never_touch_roots_and_keep_a_repository_side_edit() {
    let fx = fixture("turn", "");
    let snapshot = |p: &Path| -> Vec<(PathBuf, u64)> {
        walk(p)
            .into_iter()
            .map(|f| {
                let m = fs::symlink_metadata(&f).unwrap();
                (f, m.len())
            })
            .collect()
    };
    let before = (snapshot(&fx.claude), snapshot(&fx.work));
    run(&fx, &["init", "--no-backfill"]);
    // A hand edit in the clone is kept by the next sweep, committed, and
    // waits for `memsaga sync`; the live file is not touched by a sweep.
    fs::write(fx.repo.join("claude/CLAUDE.md"), "# hand edited in repo\n").unwrap();
    run(&fx, &["sweep"]);
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/CLAUDE.md")).unwrap(),
        "# hand edited in repo\n"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/CLAUDE.md"]),
        "# hand edited in repo\n"
    );
    let v = status_json(&fx);
    assert!(v["incoming"]["claude/CLAUDE.md"].is_object(), "{v}");
    hook(&fx, &stop("s4"));
    assert_eq!(
        (snapshot(&fx.claude), snapshot(&fx.work)),
        before,
        "a root changed"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# global\n"
    );
}

fn walk(p: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    fn rec(p: &Path, v: &mut Vec<PathBuf>) {
        for e in fs::read_dir(p).unwrap() {
            let e = e.unwrap();
            let path = e.path();
            v.push(path.clone());
            if e.file_type().unwrap().is_dir() {
                rec(&path, v);
            }
        }
    }
    rec(p, &mut v);
    v.sort();
    v
}

#[test]
fn reporter_prints_once_per_batch_of_commits() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let first = run(&fx, &["report"]); // consumes the import commit event
    assert!(
        first.contains("systemMessage") && first.contains("memsaga:"),
        "{first}"
    );
    let again = run(&fx, &["report"]);
    assert!(again.trim().is_empty(), "nothing new: {again:?}");
    fs::write(
        fx.claude.join("projects/-h-git-a/memory/one.md"),
        "changed fact\n",
    )
    .unwrap();
    hook(&fx, &stop("s5"));
    let third = run(&fx, &["report"]);
    assert!(third.contains("1 file committed"), "{third}");
}

#[test]
fn install_and_uninstall_preserve_foreign_hooks() {
    let fx = fixture("turn", "");
    let settings = fx.claude.join("settings.json");
    fs::write(&settings, r#"{"model":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/other/status.sh","timeout":5}]}]}}"#).unwrap();
    let out = run(&fx, &["install", "--bin", "/usr/local/bin/memsaga"]);
    assert!(out.contains("hooks registered"), "{out}");
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["model"], "x");
    let stop_cmds: Vec<String> = v["hooks"]["Stop"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| {
            e["hooks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["command"].as_str().unwrap().to_string())
        })
        .collect();
    assert!(
        stop_cmds.contains(&"/other/status.sh".to_string()),
        "foreign hook lost: {stop_cmds:?}"
    );
    assert!(stop_cmds.contains(&"/usr/local/bin/memsaga hook".to_string()));
    assert!(stop_cmds.contains(&"/usr/local/bin/memsaga report".to_string()));
    assert_eq!(
        v["hooks"]["PostToolUse"][0]["matcher"],
        "Write|Edit|MultiEdit|NotebookEdit"
    );
    assert_eq!(v["hooks"]["PostToolUse"][0]["hooks"][0]["async"], true);
    assert!(v["hooks"]["SessionEnd"].is_array());
    // Two-way sync's hooks run synchronously (they must finish before the
    // session reads), with room for a fetch.
    for (event, matcher) in [
        ("SessionStart", None),
        ("UserPromptSubmit", None),
        ("PreToolUse", Some("Read|Write|Edit|MultiEdit")),
    ] {
        let entry = &v["hooks"][event][0];
        assert_eq!(entry["hooks"][0]["command"], "/usr/local/bin/memsaga hook");
        assert!(
            entry["hooks"][0]["async"].is_null(),
            "{event} must not be async"
        );
        assert_eq!(entry["hooks"][0]["timeout"], 30);
        assert_eq!(entry["matcher"].as_str(), matcher);
    }
    assert!(fx.claude.join("settings.json.memsaga-bak").exists());
    let out2 = run(&fx, &["install", "--bin", "/usr/local/bin/memsaga"]);
    assert!(out2.contains("already registered"), "{out2}");
    let out3 = run(&fx, &["uninstall"]);
    assert!(out3.contains("hooks removed"), "{out3}");
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    let stop_cmds: Vec<String> = v["hooks"]["Stop"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| {
            e["hooks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["command"].as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(stop_cmds, vec!["/other/status.sh".to_string()]);
    assert!(v["hooks"].get("PostToolUse").is_none());
    // the second root, which had no hooks, must also be clean after uninstall
    let w: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.work.join("settings.json")).unwrap()).unwrap();
    assert!(
        w.get("hooks")
            .map(|h| h.as_object().map(|o| o.is_empty()).unwrap_or(true))
            .unwrap_or(true),
        "{w}"
    );
}

#[test]
fn install_registers_the_stable_path_link_not_a_versioned_folder() {
    // Homebrew runs the binary from Cellar/memsaga/<version>/bin behind a
    // link in <prefix>/bin. On Linux current_exe resolves the link, and an
    // upgrade removes the versioned folder, so hooks registered with that
    // path would run nothing after `brew upgrade`.
    let fx = fixture("turn", "");
    let brew = fx._tmp.path().join("brew");
    let cellar = brew.join("Cellar/memsaga/0.1.3/bin/memsaga");
    fs::create_dir_all(cellar.parent().unwrap()).unwrap();
    fs::copy(assert_cmd::cargo::cargo_bin("memsaga"), &cellar).unwrap();
    let link = brew.join("bin/memsaga");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../Cellar/memsaga/0.1.3/bin/memsaga", &link).unwrap();
    let elsewhere = fx._tmp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    let settings = fx.claude.join("settings.json");
    let registered = |exe: &Path, path: &str| -> String {
        // Linux refuses to run a file that is still open for writing ("Text
        // file busy"): another test's process, forked while `fs::copy` above
        // had the copy open, can hold that descriptor for a moment. Retry.
        let mut tries = 0;
        let out = loop {
            match Command::new(exe)
                .env("MEMSAGA_CONFIG", &fx.cfg)
                .env("PATH", path)
                .args(["install", "--root"])
                .arg(&fx.claude)
                .output()
            {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                other => break other.unwrap(),
            }
        };
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        v["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let path = |first: &Path| format!("{}:/usr/bin:/bin", first.display());

    // Run from the versioned folder (what Linux reports): the link on PATH is
    // the same file, so the link is registered.
    let cmd = registered(&cellar, &path(&brew.join("bin")));
    assert_eq!(cmd, format!("{} hook", link.display()), "{cmd}");

    // No PATH entry is the same file: the path it ran from stays.
    let cmd = registered(&cellar, &path(&elsewhere));
    assert_eq!(cmd, format!("{} hook", cellar.display()), "{cmd}");

    // Run from a folder that is itself on PATH: unchanged, even when another
    // PATH entry links to the same file.
    let p = format!(
        "{}:{}",
        brew.join("bin").display(),
        path(cellar.parent().unwrap())
    );
    let cmd = registered(&cellar, &p);
    assert_eq!(cmd, format!("{} hook", cellar.display()), "{cmd}");
}

#[test]
fn backfill_replays_transcripts_into_dated_commits() {
    let fx = fixture("turn", "");
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    // Current live content is "fact\n" (from the fixture). History says it was v1, then edited to v2,
    // then a failed Write that must be ignored.
    let transcript = format!(
        concat!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{p}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
            "{{\"type\":\"user\",\"timestamp\":\"2026-08-01T10:00:01.000Z\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"ok\"}}]}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-02T11:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"Edit\",\"input\":{{\"file_path\":\"{p}\",\"old_string\":\"v1\",\"new_string\":\"v2\"}}}}]}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-03T12:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{p}\",\"content\":\"should not land\\n\"}}}}]}}}}\n",
            "{{\"type\":\"user\",\"timestamp\":\"2026-08-03T12:00:01.000Z\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t3\",\"is_error\":true,\"content\":\"denied\"}}]}}}}\n",
        ),
        p = mem.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = run(&fx, &["init"]);
    assert!(out.contains("backfill: 2 ops -> 2 commits"), "{out}");
    let dates = git(&fx, &["log", "--format=%ad", "--date=short"]);
    assert!(
        dates.contains("2026-08-01") && dates.contains("2026-08-02"),
        "{dates}"
    );
    let shas: Vec<String> = git(&fx, &["log", "--format=%H", "--reverse"])
        .lines()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(shas.len(), 3, "2 backfill + 1 import");
    let v1 = git(
        &fx,
        &[
            "show",
            &format!("{}:claude/memory/-h-git-a/one.md", shas[0]),
        ],
    );
    let v2 = git(
        &fx,
        &[
            "show",
            &format!("{}:claude/memory/-h-git-a/one.md", shas[1]),
        ],
    );
    assert_eq!(v1, "v1 fact\n");
    assert_eq!(v2, "v2 fact\n");
    // the import commit brings the file to its real current content
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "fact\n"
    );
    let msg = git(&fx, &["log", "--format=%B", "-1", &shas[0]]);
    assert!(
        msg.contains("Event: backfill") && msg.contains("Session: s-old"),
        "{msg}"
    );
}

#[test]
fn status_reports_recent_events() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let out = run(&fx, &["status"]);
    assert!(
        out.contains("head:") && out.contains("commit") && out.contains("import"),
        "{out}"
    );
}

#[test]
fn config_change_triggers_a_sweep_and_the_config_mirrors_itself() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let files = head_files(&fx);
    assert!(
        files.iter().any(|f| f == "memsaga/config.toml"),
        "{files:?}"
    );
    let before = commits(&fx);
    // A Stop with nothing new is a no-op.
    hook(&fx, &stop("s0"));
    assert_eq!(commits(&fx), before);
    // Widen the scope to settings.json (its mtime is older than the marker).
    let extra = fx.claude.parent().unwrap().join("extra.json");
    write(&extra, "{\"extra\":true}\n");
    let toml = fs::read_to_string(&fx.cfg).unwrap();
    write(
        &fx.cfg,
        &format!(
            "files = [\"CLAUDE.md\", \"settings.json\"]\nextra_files = [\"{}\"]\n{toml}",
            extra.display()
        ),
    );
    hook(&fx, &stop("s1"));
    assert_eq!(commits(&fx), before + 1, "config change must sweep");
    let files = head_files(&fx);
    for want in [
        "claude/settings.json",
        "claude-work/settings.json",
        "memsaga/config.toml",
    ] {
        assert!(files.iter().any(|f| f == want), "missing {want}: {files:?}");
    }
    assert!(
        files
            .iter()
            .any(|f| f.starts_with("extra/") && f.ends_with("/extra.json")),
        "{files:?}"
    );
    // The extra file is watched by mtime like everything else.
    let before = commits(&fx);
    write(&extra, "{\"extra\":2}\n");
    hook(&fx, &stop("s2"));
    assert_eq!(commits(&fx), before + 1);
    let out = run(&fx, &["status"]);
    assert!(
        out.contains("root claude: 1 memory dir(s)")
            && out.contains("root claude-work: 1 memory dir(s)"),
        "{out}"
    );
}

#[test]
fn throttled_push_is_deferred_not_dropped() {
    let fx = fixture("turn", "push_min_interval_secs = 4\n");
    run(&fx, &["init", "--no-backfill"]);
    let origin = fx.repo.parent().unwrap().join("origin.git");
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap()
        .success());
    git(&fx, &["remote", "add", "origin", origin.to_str().unwrap()]);
    run(&fx, &["push"]); // sets last-push = now
    let branch = git(&fx, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();
    let origin_head = || {
        let out = std::process::Command::new("git")
            .arg(format!("--git-dir={}", origin.display()))
            .args(["rev-parse", &format!("refs/heads/{branch}")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let before = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(origin_head(), before);

    // A commit inside the window: not pushed by this Stop, but scheduled.
    write(
        &fx.claude.join("projects/-h-git-a/memory/late.md"),
        "late\n",
    );
    hook(&fx, &stop("s1"));
    let head = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(head, before, "the Stop must have committed");
    assert_eq!(origin_head(), before, "throttled: not pushed yet");
    let marker = fx.repo.join(".git/memsaga/push-pending");
    assert!(marker.exists(), "a waiter must have been scheduled");

    // No further hook call: the detached waiter pushes on its own, records
    // the event, and removes the marker (in that order, so wait for the last).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    while marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(!marker.exists(), "deferred push never finished");
    assert_eq!(origin_head(), head, "deferred push did not reach origin");
    let events = fs::read_to_string(fx.repo.join(".git/memsaga/events.jsonl")).unwrap();
    assert!(events.contains("\"push-deferred\""), "{events}");
    assert!(
        events.contains("\"kind\":\"push\",\"event\":\"deferred\""),
        "{events}"
    );
}

#[test]
fn settings_volatile_keys_are_stripped_from_the_mirror() {
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"opus\",\"a\":1,\"effortLevel\":\"high\"}\n",
    );
    run(&fx, &["init", "--no-backfill"]);
    let mirrored = fs::read_to_string(fx.repo.join("claude/settings.json")).unwrap();
    assert!(
        !mirrored.contains("model") && !mirrored.contains("effortLevel"),
        "{mirrored}"
    );
    assert!(mirrored.contains("\"a\": 1"), "{mirrored}");
    // Toggling only the volatile keys is not a commit.
    let before = commits(&fx);
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"sonnet\",\"a\":1,\"effortLevel\":\"low\"}\n",
    );
    hook(&fx, &stop("s1"));
    assert_eq!(
        commits(&fx),
        before,
        "a model/effort toggle must not commit"
    );
    // A real change still is.
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"sonnet\",\"a\":2,\"effortLevel\":\"low\"}\n",
    );
    hook(&fx, &stop("s2"));
    assert_eq!(commits(&fx), before + 1);
}

#[test]
fn restore_keeps_the_live_volatile_settings_keys() {
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"opus\",\"a\":1}\n",
    );
    run(&fx, &["init", "--no-backfill"]);
    let rev = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"sonnet\",\"a\":2}\n",
    );
    hook(&fx, &stop("s1"));
    // Single-file and whole-tree restore both bring `a` back and keep `model`.
    run(
        &fx,
        &["restore", "claude/settings.json", "--at", &rev, "--yes"],
    );
    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(live["a"], 1);
    assert_eq!(live["model"], "sonnet");
    write(
        &fx.claude.join("settings.json"),
        "{\"model\":\"haiku\",\"a\":3}\n",
    );
    hook(&fx, &stop("s2"));
    run(&fx, &["restore", "--all", "--at", &rev, "--yes"]);
    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(live["a"], 1);
    assert_eq!(live["model"], "haiku");
}

#[test]
fn restore_all_on_a_new_machine_skips_a_missing_root_and_needs_a_clone() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rev = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    // A second machine: the main account exists but is empty, the work account does not.
    fs::remove_dir_all(&fx.work).unwrap();
    fs::remove_dir_all(&fx.claude).unwrap();
    fs::create_dir_all(&fx.claude).unwrap();
    let out = run(&fx, &["restore", "--all", "--at", &rev, "--yes"]);
    assert!(
        out.contains("root claude-work") && out.contains("does not exist on this machine"),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# global\n"
    );
    assert!(fx.claude.join("projects/-h-git-a/memory/one.md").exists());
    assert!(
        !fx.work.exists(),
        "a restore never creates a config directory"
    );
    // A sweep while the work root is absent keeps its recorded slug map.
    let before_paths = fs::read_to_string(fx.repo.join("paths.json")).unwrap();
    run(&fx, &["sweep", "--event", "partial"]);
    assert_eq!(
        fs::read_to_string(fx.repo.join("paths.json")).unwrap(),
        before_paths
    );
    // The work account signs in later: its links come back, the hook is
    // executable again, and the first sweep finds nothing to commit even
    // though this machine has no prompt history to resolve slugs from.
    fs::create_dir_all(&fx.work).unwrap();
    let out = run(&fx, &["restore", "--all", "--at", &rev, "--yes"]);
    assert!(out.contains("link"), "{out}");
    assert_eq!(
        fs::read_link(fx.work.join("CLAUDE.md")).unwrap(),
        fx.claude.join("CLAUDE.md")
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(fx.claude.join("hooks/x.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert!(mode & 0o111 != 0, "hook not executable: {mode:o}");
    }
    let before = commits(&fx);
    run(&fx, &["sweep", "--event", "verify"]);
    assert_eq!(
        commits(&fx),
        before,
        "a faithful restore leaves nothing to commit: {}",
        git(&fx, &["show", "--stat", "HEAD"])
    );
    // No clone at all: a clear message instead of a raw git error.
    let moved = fx.repo.with_file_name("repo-moved");
    fs::rename(&fx.repo, &moved).unwrap();
    let err = cmd(&fx)
        .args(["restore", "--all", "--at", "HEAD"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&err.stderr);
    assert!(
        !err.status.success() && stderr.contains("clone the data repository"),
        "{stderr}"
    );
}

#[test]
fn restore_all_puts_every_root_back_to_a_revision_without_deleting() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rev = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    // Change two files, add a third, then commit the new state.
    write(&fx.claude.join("CLAUDE.md"), "# changed\n");
    write(
        &fx.work.join("projects/-h-git-a/memory/w.md"),
        "work changed\n",
    );
    write(&fx.claude.join("projects/-h-git-a/memory/new.md"), "new\n");
    hook(&fx, &stop("s1"));
    // Declining leaves everything as it is.
    let declined = cmd(&fx)
        .args(["restore", "--all", "--at", &rev])
        .write_stdin("n\n")
        .output()
        .unwrap();
    let declined_out = String::from_utf8_lossy(&declined.stdout);
    assert!(
        declined_out.contains("not restored") && declined_out.contains("-# changed"),
        "{declined_out}"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# changed\n"
    );
    // A deleted memory directory is recreated on the way back.
    fs::remove_dir_all(fx.work.join("projects/-h-git-a/memory")).unwrap();
    hook(&fx, &stop("s2"));
    let out = run(&fx, &["restore", "--all", "--at", &rev, "--yes"]);
    assert!(out.contains("2 file(s) differ"), "{out}");
    assert!(out.contains("symlink(s) skipped"), "{out}");
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# global\n"
    );
    assert_eq!(
        fs::read_to_string(fx.work.join("projects/-h-git-a/memory/w.md")).unwrap(),
        "work fact\n"
    );
    // Never deletes: the file added after `rev` survives.
    assert!(fx.claude.join("projects/-h-git-a/memory/new.md").exists());
    // Idempotent.
    let out = run(&fx, &["restore", "--all", "--at", &rev, "--yes"]);
    assert!(out.contains("nothing to restore"), "{out}");
    // Both forms of misuse are refused.
    assert!(!cmd(&fx)
        .args(["restore"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!cmd(&fx)
        .args(["restore", "--all", "claude/CLAUDE.md"])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn companions_subcommand_lists_status_and_source() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let out = run(&fx, &["companions"]);
    assert!(out.starts_with("no companions under"), "{out}");
    write(
        &fx.repo.join("companion/webapp/docs/a.zh-tw.md"),
        "---\ntype: Translation\nsources:\n  - resource: ~/git/webapp/docs/a.md\n    commit: abc\nstatus: stable\n---\n# 中文\n",
    );
    write(
        &fx.repo.join("companion/webapp/docs/new.zh-tw.md"),
        "---\nstatus: draft\nsources: []\n---\n# 草稿\n",
    );
    write(&fx.repo.join("companion/other/x.zh-tw.md"), "plain\n");
    write(
        &fx.repo.join("companion/webapp/_notes/eval.md"),
        "---\ntype: Note\nrelates_to:\n  - docs/a.md\n  - acme/webapp#7\nstatus: stable\n---\n# eval\n",
    );
    let out = run(&fx, &["companions"]);
    assert!(out.contains("stable  webapp/docs/a.zh-tw.md"), "{out}");
    assert!(out.contains("<- ~/git/webapp/docs/a.md"), "{out}");
    assert!(out.contains("draft   webapp/docs/new.zh-tw.md"), "{out}");
    assert!(out.contains("(no source yet)"), "{out}");
    assert!(out.contains("-       other/x.zh-tw.md"), "{out}");
    assert!(
        out.contains("webapp/_notes/eval.md") && out.contains("~ docs/a.md, acme/webapp#7"),
        "{out}"
    );
    let out = run(&fx, &["companions", "webapp"]);
    assert!(
        out.contains("webapp/docs/a.zh-tw.md") && !out.contains("other/"),
        "{out}"
    );
    let out = run(&fx, &["companions", "nope"]);
    assert!(out.starts_with("no companions for nope"), "{out}");
}

#[test]
fn companions_are_listed_in_the_index() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    write(
        &fx.repo.join("companion/webapp/docs/a.zh-tw.md"),
        "# 中文\n",
    );
    write(&fx.repo.join("companion/webapp/docs/b (1).md"), "x\n");
    hook(&fx, &stop("s1"));
    let idx = fs::read_to_string(fx.repo.join("index.md")).unwrap();
    assert!(
        idx.contains("[webapp/docs/a.zh-tw.md](companion/webapp/docs/a.zh-tw.md)"),
        "{idx}"
    );
    assert!(
        idx.contains("[webapp/docs/b (1).md](companion/webapp/docs/b%20%281%29.md)"),
        "{idx}"
    );
}

#[test]
fn diff_shows_what_the_next_sweep_would_commit() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let clean = run(&fx, &["diff"]);
    assert!(clean.contains("no changes"), "{clean}");
    fs::write(
        fx.claude.join("projects/-h-git-a/memory/one.md"),
        "fact, now longer\n",
    )
    .unwrap();
    let out = run(&fx, &["diff", "--stat"]);
    assert!(out.contains("-h-git-a/one.md"), "{out}");
    assert!(
        !out.contains("+fact, now longer"),
        "stat must not include the patch: {out}"
    );
    let full = run(&fx, &["diff"]);
    assert!(full.contains("+fact, now longer"), "{full}");
    // diff must not commit, and must not touch what the user staged in the real index
    assert_eq!(commits(&fx), 1);
    write(&fx.repo.join("manual/staged.md"), "mine\n");
    git(&fx, &["add", "manual/staged.md"]);
    run(&fx, &["diff"]);
    let staged = git(&fx, &["diff", "--cached", "--name-only"]);
    assert_eq!(
        staged.trim(),
        "manual/staged.md",
        "real index changed: {staged}"
    );
}

#[test]
fn restore_writes_an_old_version_back_only_when_confirmed() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    fs::write(&live, "fact v2\n").unwrap();
    hook(&fx, &stop("s1"));
    assert_eq!(commits(&fx), 2);
    // Declined: nothing changes.
    let out = cmd(&fx)
        .args(["restore", "claude/memory/-h-git-a/one.md", "--at", "HEAD~1"])
        .write_stdin("n\n")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("-fact v2") && text.contains("+fact") && text.contains("not restored"),
        "{text}"
    );
    assert_eq!(fs::read_to_string(&live).unwrap(), "fact v2\n");
    // Confirmed with --yes: the live file gets the old content and the turn is dirty.
    let out = run(
        &fx,
        &[
            "restore",
            "claude/memory/-h-git-a/one.md",
            "--at",
            "HEAD~1",
            "--yes",
        ],
    );
    assert!(out.contains("restored"), "{out}");
    assert_eq!(fs::read_to_string(&live).unwrap(), "fact\n");
    assert!(fx.repo.join(".git/memsaga/dirty").exists());
    hook(&fx, &stop("s1"));
    assert_eq!(
        commits(&fx),
        3,
        "the restored state is committed at the next Stop"
    );
    // A live path works too, and a deleted file can be brought back.
    fs::remove_file(&live).unwrap();
    hook(&fx, &stop("s1"));
    let out = run(
        &fx,
        &["restore", live.to_str().unwrap(), "--at", "HEAD~1", "--yes"],
    );
    assert!(out.contains("restored"), "{out}");
    assert_eq!(fs::read_to_string(&live).unwrap(), "fact\n");
    // A directory is not restorable.
    let dir_out = cmd(&fx)
        .args(["restore", "claude/memory/-h-git-a", "--yes"])
        .output()
        .unwrap();
    assert!(
        !dir_out.status.success()
            && String::from_utf8_lossy(&dir_out.stderr).contains("not a file")
    );
    // A live path that resolves outside every root (a skill dir symlinked away) is refused.
    let outside = fx.claude.parent().unwrap().join("elsewhere/foo");
    write(&outside.join("SKILL.md"), "outside\n");
    fs::remove_dir_all(fx.claude.join("skills/foo")).unwrap();
    std::os::unix::fs::symlink(&outside, fx.claude.join("skills/foo")).unwrap();
    let esc = cmd(&fx)
        .args(["restore", "claude/skills/foo/SKILL.md", "--yes"])
        .output()
        .unwrap();
    assert!(
        !esc.status.success(),
        "must refuse writing through an escaping symlink"
    );
    assert!(String::from_utf8_lossy(&esc.stderr).contains("outside every mirrored root"));
    assert_eq!(
        fs::read_to_string(outside.join("SKILL.md")).unwrap(),
        "outside\n",
        "nothing written outside"
    );
    // Out-of-scope paths are refused before anything is written.
    let out = cmd(&fx)
        .args(["restore", "claude/settings.json", "--yes"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not inside"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_skills_writes_bundled_skills_without_touching_hooks() {
    let fx = fixture("turn", "");
    let settings_before = fs::read_to_string(fx.claude.join("settings.json")).unwrap();
    let out = run(
        &fx,
        &[
            "install",
            "--root",
            fx.claude.to_str().unwrap(),
            "--skills",
            "--no-hooks",
        ],
    );
    assert!(
        out.contains("skills/memsaga-history: written")
            && out.contains("skills/companion-docs: written")
            && out.contains("skills/companions: written"),
        "{out}"
    );
    assert!(fx.claude.join("skills/memsaga-history/SKILL.md").exists());
    assert!(
        fs::read_to_string(fx.claude.join("skills/companion-docs/SKILL.md"))
            .unwrap()
            .starts_with("---\nname: companion-docs")
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("settings.json")).unwrap(),
        settings_before,
        "--no-hooks must not touch settings"
    );
    let again = run(
        &fx,
        &[
            "install",
            "--root",
            fx.claude.to_str().unwrap(),
            "--skill",
            "memsaga-history",
            "--no-hooks",
        ],
    );
    assert!(
        again.contains("memsaga-history: up to date") && !again.contains("companion-docs"),
        "{again}"
    );
    let bad = cmd(&fx)
        .args(["install", "--skill", "nope", "--no-hooks"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

#[test]
fn legacy_projects_layout_is_renamed_and_old_revisions_stay_restorable() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // Rewrite HEAD into the layout used before 2026-09-18.
    fs::create_dir_all(fx.repo.join("claude/projects/-h-git-a")).unwrap();
    git(
        &fx,
        &[
            "mv",
            "claude/memory/-h-git-a",
            "claude/projects/-h-git-a/memory",
        ],
    );
    git(&fx, &["commit", "-q", "-m", "legacy layout"]);
    let legacy = git(&fx, &["rev-parse", "HEAD"]).trim().to_string();
    let before = commits(&fx);

    // A plain Stop moves it back even though nothing in the live root changed.
    hook(&fx, &stop("s0"));
    assert_eq!(commits(&fx), before + 1);
    let subject = git(&fx, &["log", "-1", "--format=%s"]);
    assert!(
        subject.contains("claude:memory:-h-git-a") && !subject.contains("claude:projects"),
        "{subject}"
    );
    let files = head_files(&fx);
    assert!(
        files.iter().any(|f| f == "claude/memory/-h-git-a/one.md"),
        "{files:?}"
    );
    assert!(
        !files.iter().any(|f| f.starts_with("claude/projects/")),
        "{files:?}"
    );
    assert!(!fx.repo.join("claude/projects").exists());
    // git sees the move as a rename, so history follows the file across it.
    let followed = git(
        &fx,
        &[
            "log",
            "--follow",
            "--format=%h",
            "--",
            "claude/memory/-h-git-a/one.md",
        ],
    );
    assert!(followed.lines().count() >= 2, "{followed}");

    // A revision from before the move is still readable through the new path.
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&live, "changed after the move\n");
    hook(&fx, &stop("s1"));
    let out = run(
        &fx,
        &[
            "restore",
            "claude/memory/-h-git-a/one.md",
            "--at",
            &legacy,
            "--yes",
        ],
    );
    assert!(out.contains("restored"), "{out}");
    assert_eq!(fs::read_to_string(&live).unwrap(), "fact\n");
    // The old spelling is still accepted as input.
    write(&live, "changed again\n");
    hook(&fx, &stop("s2"));
    let out = run(
        &fx,
        &[
            "restore",
            "claude/projects/-h-git-a/memory/one.md",
            "--at",
            &legacy,
            "--yes",
        ],
    );
    assert!(out.contains("restored"), "{out}");
    assert_eq!(fs::read_to_string(&live).unwrap(), "fact\n");
}

#[test]
fn dirs_may_not_name_memory_or_projects() {
    let fx = fixture("turn", "dirs = [\"skills\", \"memory\"]\n");
    let out = cmd(&fx).arg("config").output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("must not contain \"memory\""),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn status_json(fx: &Fx) -> serde_json::Value {
    serde_json::from_str(&run(fx, &["status", "--json"])).unwrap()
}

#[test]
fn status_json_reports_state_and_a_failing_push_without_sweeping() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let v = status_json(&fx);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["initialised"], true);
    assert!(!v["head"].as_str().unwrap().is_empty(), "{v}");
    assert_eq!(v["config"]["present"], true);
    assert_eq!(v["config"]["missing"], false);
    assert!(v["origin"].is_null(), "{v}");
    assert_eq!(v["roots"].as_array().unwrap().len(), 2);
    assert_eq!(v["roots"][0]["memory_dirs"], 1);
    assert_eq!(v["events"][0]["kind"], "commit");
    assert_eq!(v["events"][0]["event"], "import");

    // Read-only: an edit is not swept by asking for the status.
    let before = commits(&fx);
    write(&fx.claude.join("CLAUDE.md"), "# edited\n");
    status_json(&fx);
    assert_eq!(commits(&fx), before);

    // An origin that cannot be reached: the push fails and status says so.
    git(&fx, &["remote", "add", "origin", "/nonexistent/origin.git"]);
    assert!(!cmd(&fx).arg("push").output().unwrap().status.success());
    let v = status_json(&fx);
    assert_eq!(v["origin"]["push_failing"], true, "{v}");
    assert!(!v["origin"]["push_error"].as_str().unwrap().is_empty());
    assert!(run(&fx, &["status"]).contains("the last push failed"));
}

#[test]
fn a_folder_in_extra_files_is_reported_instead_of_silently_skipped() {
    let fx = fixture("turn", "");
    let home = fx.claude.parent().unwrap();
    let folder = home.join("notes");
    write(&folder.join("plan.md"), "plan\n");
    let file = home.join("todo.md");
    write(&file, "todo\n");
    let toml = fs::read_to_string(&fx.cfg).unwrap();
    write(
        &fx.cfg,
        &format!(
            "extra_files = [\"{}\", \"{}\"]\n{toml}",
            folder.display(),
            file.display()
        ),
    );
    run(&fx, &["init", "--no-backfill"]);
    // The file is mirrored; the folder is not, and the commands say why.
    let files = head_files(&fx);
    assert!(files.iter().any(|f| f.ends_with("/todo.md")), "{files:?}");
    assert!(!files.iter().any(|f| f.ends_with("/plan.md")), "{files:?}");
    let out = run(&fx, &["status"]);
    let folder_entry = folder.display().to_string();
    assert!(
        out.contains(&format!("extra_files entry {folder_entry} is a folder")),
        "{out}"
    );
    // It names both ways out: list the files, or move the folder into dirs.
    assert!(
        out.contains("one by one") && out.contains("add it to dirs"),
        "{out}"
    );
    assert!(!out.contains("todo.md is a folder"), "{out}");
    let v = status_json(&fx);
    assert_eq!(
        v["config"]["extra_folders"],
        serde_json::json!([folder_entry])
    );
    assert!(run(&fx, &["config"]).contains("is a folder"));
}

#[test]
fn repo_prints_only_the_data_repository_path_and_fails_before_init() {
    let fx = fixture("turn", "");
    // Before init there is no data repository: an error, and nothing on stdout
    // that `cd "$(memsaga repo)"` could act on.
    let out = cmd(&fx).arg("repo").output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no memsaga data repository"),
        "{out:?}"
    );
    run(&fx, &["init", "--no-backfill"]);
    assert_eq!(run(&fx, &["repo"]), format!("{}\n", fx.repo.display()));
}

#[test]
fn a_missing_config_file_is_reported_until_it_is_back() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    run(&fx, &["report"]); // consumes the import notice
    let moved = fx.cfg.with_extension("moved");
    fs::rename(&fx.cfg, &moved).unwrap();
    // The env stands in for a default config that finds the same repo.
    let roots = format!("{}:{}", fx.claude.display(), fx.work.display());
    let without_file = |args: &[&str]| {
        let out = cmd(&fx)
            .env("MEMSAGA_REPO", &fx.repo)
            .env("MEMSAGA_ROOTS", &roots)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let r = without_file(&["report"]);
    assert!(
        r.contains("is missing") && r.contains("show HEAD:memsaga/config.toml"),
        "{r}"
    );
    assert!(
        without_file(&["report"]).contains("is missing"),
        "every turn"
    );
    let v: serde_json::Value = serde_json::from_str(&without_file(&["status", "--json"])).unwrap();
    assert_eq!(v["config"]["present"], false);
    assert_eq!(v["config"]["missing"], true);
    assert!(without_file(&["status"]).contains("is missing"));
    fs::rename(&moved, &fx.cfg).unwrap();
    assert!(run(&fx, &["report"]).trim().is_empty());
}

#[test]
fn the_reporter_follows_events_across_log_rotation() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    run(&fx, &["report"]);
    let state = fx.repo.join(".git/memsaga");
    let memory = fx.claude.join("projects/-h-git-a/memory/one.md");
    // A one-byte limit: each of these sweeps rotates the log right after
    // recording its commit, so the reporter's file is gone twice over.
    for (i, session) in ["s1", "s2"].iter().enumerate() {
        write(&memory, &format!("edit {i}\n"));
        let out = cmd(&fx)
            .env("MEMSAGA_EVENTS_MAX_BYTES", "1")
            .arg("hook")
            .write_stdin(stop(session))
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let rotated = fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("events-"))
        .count();
    assert_eq!(rotated, 2);
    assert!(!state.join("events.jsonl").exists());
    let r = run(&fx, &["report"]);
    assert!(r.contains("2 files committed"), "{r}");
    // Next turn, no rotation: a fresh events.jsonl, read from its start.
    write(&memory, "edit 3\n");
    hook(&fx, &stop("s3"));
    let r = run(&fx, &["report"]);
    assert!(r.contains("1 file committed"), "{r}");
    assert!(run(&fx, &["report"]).trim().is_empty());
}

#[test]
fn a_pre_rotation_offset_still_finds_commits_in_the_rotated_log() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    run(&fx, &["report"]);
    // What a binary from before rotation existed left behind: a bare offset.
    let state = fx.repo.join(".git/memsaga");
    let len = fs::metadata(state.join("events.jsonl")).unwrap().len();
    fs::write(state.join("report-offset"), len.to_string()).unwrap();
    // The first sweep after the upgrade rotates before the reporter runs.
    write(&fx.claude.join("projects/-h-git-a/memory/one.md"), "edit\n");
    let out = cmd(&fx)
        .env("MEMSAGA_EVENTS_MAX_BYTES", "1")
        .arg("hook")
        .write_stdin(stop("s1"))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!state.join("events.jsonl").exists());
    let r = run(&fx, &["report"]);
    assert!(r.contains("1 file committed"), "{r}");
}

#[test]
fn two_same_length_edits_within_one_second_are_both_mirrored() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let memory = fx.claude.join("projects/-h-git-a/memory/one.md");
    let at = |content: &str, nanos: u32| {
        write(&memory, content);
        let t = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, nanos);
        fs::File::options()
            .write(true)
            .open(&memory)
            .unwrap()
            .set_modified(t)
            .unwrap();
        hook(&fx, &post_tool_use(&memory, "s1"));
        hook(&fx, &stop("s1"));
    };
    at("aaaa\n", 100_000_000);
    at("bbbb\n", 600_000_000);
    let mirrored = git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]);
    assert_eq!(mirrored, "bbbb\n");
    // A filesystem that keeps whole seconds: both edits read back with the
    // same mtime, so only the contents can tell them apart.
    at("cccc\n", 0);
    at("dddd\n", 0);
    let mirrored = git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]);
    assert_eq!(mirrored, "dddd\n");
}

#[test]
fn a_commit_names_the_session_title_but_not_the_prompt() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let transcript = fx.repo.parent().unwrap().join("t.jsonl");
    write(
        &transcript,
        concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"old title\"}\n",
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"older prompt\"}\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"noise\"}}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"memsaga work\"}\n",
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"\\n  fix the reporter  \\nsecond line\"}\n",
        ),
    );
    write(&fx.claude.join("CLAUDE.md"), "# changed\n");
    hook(
        &fx,
        &format!(
            "{{\"hook_event_name\":\"Stop\",\"session_id\":\"s1\",\"cwd\":\"/h/git/a\",\"transcript_path\":\"{}\"}}",
            transcript.display()
        ),
    );
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    assert!(
        msg.starts_with("[memsaga work] claude:CLAUDE.md\n"),
        "{msg}"
    );
    assert!(msg.contains("\nSession-Title: memsaga work\n"), "{msg}");
    assert!(!msg.contains("fix the reporter"), "{msg}");
    // Large tool output after the title: it lies megabytes back, and the
    // 1 MiB chunk boundary falls inside its line.
    let line = "{\"type\":\"user\",\"message\":{\"content\":\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}}\n";
    let mut text = String::from("{\"type\":\"custom-title\",\"customTitle\":\"far back\"}\n");
    let mut filler = line.repeat((2 << 20) / line.len());
    filler.push_str(&"y".repeat((1 << 20) - 10 - (filler.len() % (1 << 20))));
    filler.push('\n');
    text.push_str(&filler);
    write(&transcript, &text);
    write(&fx.claude.join("CLAUDE.md"), "# far\n");
    hook(
        &fx,
        &format!(
            "{{\"hook_event_name\":\"Stop\",\"session_id\":\"s1\",\"cwd\":\"/h/git/a\",\"transcript_path\":\"{}\"}}",
            transcript.display()
        ),
    );
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    assert!(msg.contains("\nSession-Title: far back\n"), "{msg}");
    // A long title is cut in the subject, kept whole in the trailer.
    let long = "a session title that is much longer than the subject can hold > and then a second step > and a third step > ref";
    assert!(long.chars().count() > 100);
    write(
        &transcript,
        &format!("{{\"type\":\"custom-title\",\"customTitle\":\"{long}\"}}\n"),
    );
    write(&fx.claude.join("CLAUDE.md"), "# long\n");
    hook(
        &fx,
        &format!(
            "{{\"hook_event_name\":\"Stop\",\"session_id\":\"s1\",\"cwd\":\"/h/git/a\",\"transcript_path\":\"{}\"}}",
            transcript.display()
        ),
    );
    let subject = git(&fx, &["log", "-1", "--format=%s"]);
    assert_eq!(
        subject.trim_end(),
        "[a session title that is much...] claude:CLAUDE.md"
    );
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    assert!(msg.contains(&format!("\nSession-Title: {long}\n")), "{msg}");
    // Without a transcript the trailer is simply absent.
    write(&fx.claude.join("CLAUDE.md"), "# changed again\n");
    hook(&fx, &stop("s2"));
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    assert!(msg.starts_with("Stop: claude:CLAUDE.md\n"), "{msg}");
    assert!(!msg.contains("Session-Title:"), "{msg}");
}

/// A bare repository standing in for origin, and a second clone of it
/// standing in for GitHub's web editor or another machine.
fn with_origin(fx: &Fx) -> (PathBuf, PathBuf) {
    let base = fx.repo.parent().unwrap();
    let origin = base.join("origin.git");
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap()
        .success());
    git(fx, &["remote", "add", "origin", origin.to_str().unwrap()]);
    run(fx, &["push"]);
    let other = base.join("other");
    assert!(std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&other)
        .status()
        .unwrap()
        .success());
    (origin, other)
}

/// git in another directory, with an identity and no signing.
fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=other",
            "-c",
            "user.email=o@o",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Commit `content` to `rel` in the other clone and push it.
fn push_from_other(other: &Path, rel: &str, content: Option<&str>) {
    match content {
        Some(c) => write(&other.join(rel), c),
        None => fs::remove_file(other.join(rel)).unwrap(),
    }
    git_at(other, &["add", "-A"]);
    git_at(other, &["commit", "-q", "-m", "edited elsewhere"]);
    git_at(other, &["push", "-q"]);
}

#[test]
fn an_edit_on_origin_is_merged_on_push_and_reaches_the_live_file_on_sync() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# from github\n"));
    // A local change; its push is rejected, then origin is merged in.
    write(
        &fx.claude.join("projects/-h-git-a/memory/one.md"),
        "local\n",
    );
    hook(&fx, &stop("s1"));
    run(&fx, &["push"]);
    git_at(&other, &["pull", "-q"]);
    assert_eq!(
        fs::read_to_string(other.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "local\n",
        "the local commit reached origin"
    );
    // The edit from origin waits; neither the push nor a sweep undoes it.
    let v = status_json(&fx);
    assert!(v["incoming"]["claude/CLAUDE.md"].is_object(), "{v}");
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# global\n"
    );
    write(
        &fx.claude.join("projects/-h-git-a/memory/one.md"),
        "local 2\n",
    );
    hook(&fx, &stop("s2"));
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/CLAUDE.md")).unwrap(),
        "# from github\n"
    );
    // The reporter says once that something waits.
    let r = run(&fx, &["report"]);
    assert!(
        r.contains("memsaga sync") && r.contains("claude/CLAUDE.md"),
        "{r}"
    );
    assert!(!run(&fx, &["report"]).contains("memsaga sync"));
    // sync writes it to the live file and empties the list.
    let out = run(&fx, &["sync"]);
    assert!(
        out.contains("written to the live files: claude/CLAUDE.md"),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# from github\n"
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

#[test]
fn both_sides_editing_different_lines_merge_and_the_same_line_conflicts() {
    let fx = fixture("turn", "");
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&one, "a\nb\nc\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // Different lines: origin changes the first, the live file the last.
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("A\nb\nc\n"));
    write(&one, "a\nb\nC\n");
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(&one).unwrap(), "A\nb\nC\n");
    git_at(&other, &["pull", "-q"]);
    assert_eq!(
        fs::read_to_string(other.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "A\nb\nC\n",
        "the merged text was committed and pushed"
    );
    // The same line on both sides: the merge stops, nothing is pushed, the
    // live file keeps its text.
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("A\nX\nC\n"));
    write(&one, "A\nY\nC\n");
    let out = cmd(&fx).arg("sync").output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("conflict") && err.contains("one.md"), "{err}");
    assert_eq!(fs::read_to_string(&one).unwrap(), "A\nY\nC\n");
}

#[test]
fn a_hand_edit_in_the_clone_merges_with_a_live_edit_or_waits_on_a_conflict() {
    let fx = fixture("turn", "");
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    let repo_one = fx.repo.join("claude/memory/-h-git-a/one.md");
    write(&one, "a\nb\nc\n");
    run(&fx, &["init", "--no-backfill"]);
    // Different lines: merged by `git merge-file` during sync.
    fs::write(&repo_one, "a\nb\nc!\n").unwrap();
    write(&one, "a!\nb\nc\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    assert_eq!(fs::read_to_string(&repo_one).unwrap(), "a\nb\nc!\n", "kept");
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(&one).unwrap(), "a!\nb\nc!\n");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "a!\nb\nc!\n"
    );
    // The same line: a conflict that waits until a side is picked.
    fs::write(&repo_one, "a!\nREPO\nc!\n").unwrap();
    write(&one, "a!\nLIVE\nc!\n");
    let out = cmd(&fx).arg("sync").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("conflict"));
    assert_eq!(fs::read_to_string(&one).unwrap(), "a!\nLIVE\nc!\n");
    assert_eq!(fs::read_to_string(&repo_one).unwrap(), "a!\nREPO\nc!\n");
    run(&fx, &["sync", "--take", "repo", one.to_str().unwrap()]);
    assert_eq!(fs::read_to_string(&one).unwrap(), "a!\nREPO\nc!\n");
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

#[test]
fn a_deletion_on_origin_deletes_the_unchanged_live_file() {
    let fx = fixture("turn", "");
    let extra = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&extra, "two\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/memory/-h-git-a/two.md", None);
    let out = run(&fx, &["sync"]);
    assert!(out.contains("deleted"), "{out}");
    assert!(!extra.exists());
    assert!(fx.claude.join("projects/-h-git-a/memory/one.md").exists());
}

#[test]
fn a_conflict_only_in_the_generated_index_resolves_itself() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // Origin rewrites the whole index, and a new project memory changes the
    // local one: the two overlap, so git cannot merge them line by line.
    push_from_other(&other, "index.md", Some("rewritten elsewhere\n"));
    let theirs = git_at(&other, &["rev-parse", "HEAD"]).trim().to_string();
    write(&fx.claude.join("projects/-h-git-c/memory/c.md"), "c\n");
    hook(&fx, &stop("s1"));
    run(&fx, &["push"]);
    let v = status_json(&fx);
    assert_eq!(v["origin"]["push_failing"], false, "{v}");
    assert!(v["incoming"].as_object().unwrap().is_empty());
    // Origin's commit is in our history, and our own index won.
    git(&fx, &["merge-base", "--is-ancestor", &theirs, "HEAD"]);
    let index = fs::read_to_string(fx.repo.join("index.md")).unwrap();
    assert!(
        !index.contains("rewritten elsewhere") && index.contains("-h-git-c"),
        "{index}"
    );
}

#[test]
fn pull_check_is_throttled_and_names_the_changed_files() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let check = |max_age: &str, path: &Path| -> serde_json::Value {
        let out = cmd(&fx)
            .env("MEMSAGA_NO_GITHUB_API", "1")
            .args(["pull", "--check", "--max-age", max_age, "--path"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let live = fx.claude.join("CLAUDE.md");
    let v = check("0", &live);
    assert_eq!(v["moved"], false, "{v}");
    assert_eq!(v["affected"], false);
    push_from_other(&other, "claude/CLAUDE.md", Some("# moved\n"));
    // Within the window the earlier answer stands: no network.
    assert_eq!(check("120", &live)["moved"], false);
    let v = check("0", &live);
    assert_eq!(v["moved"], true, "{v}");
    assert_eq!(v["affected"], true);
    assert_eq!(v["changed"][0][0], "claude/CLAUDE.md");
    assert_eq!(v["changed"][0][1], live.to_str().unwrap());
    let skills = fx.claude.join("skills/foo/SKILL.md");
    assert_eq!(check("120", &skills)["affected"], false, "another file");
    run(&fx, &["pull"]);
    assert_eq!(fs::read_to_string(&live).unwrap(), "# moved\n");
}

#[test]
fn pull_with_a_path_brings_a_fresh_hand_edit_to_the_live_file() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("CLAUDE.md");
    fs::write(fx.repo.join("claude/CLAUDE.md"), "# edited in the clone\n").unwrap();
    run(&fx, &["pull", "--path", live.to_str().unwrap()]);
    assert_eq!(
        fs::read_to_string(&live).unwrap(),
        "# edited in the clone\n"
    );
}

#[test]
fn sync_keeps_a_hand_added_file_settings_keys_and_executable_scripts() {
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    write(
        &fx.claude.join("settings.json"),
        "{\"a\": 1, \"model\": \"live-model\"}\n",
    );
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // From origin: a settings change (in mirror form, no `model`) and a new
    // version of an executable hook script.
    push_from_other(&other, "claude/settings.json", Some("{\n  \"a\": 2\n}\n"));
    push_from_other(&other, "claude/hooks/x.sh", Some("echo new\n"));
    // In the clone: a new memory file the live side does not have; the
    // sweep must not delete it as "gone from the source".
    let added = fx.repo.join("claude/memory/-h-git-a/added.md");
    fs::write(&added, "added by hand\n").unwrap();
    hook(&fx, &post_tool_use(&fx.claude.join("CLAUDE.md"), "s1"));
    hook(&fx, &stop("s1"));
    assert!(added.exists(), "the sweep kept the hand-added file");
    run(&fx, &["sync"]);
    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["a"], 2);
    assert_eq!(
        settings["model"], "live-model",
        "the live volatile key stays"
    );
    let script = fx.claude.join("hooks/x.sh");
    assert_eq!(fs::read_to_string(&script).unwrap(), "echo new\n");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o111,
            0
        );
    }
    assert_eq!(
        fs::read_to_string(fx.claude.join("projects/-h-git-a/memory/added.md")).unwrap(),
        "added by hand\n"
    );
}

#[test]
fn each_machine_keeps_its_own_memsaga_hook_path_in_a_synced_settings_json() {
    // grimmerk/memsaga#55: with settings.json mirrored, a machine on Homebrew
    // (/opt/homebrew/bin/memsaga) and one on the install script
    // ($HOME/.cargo/bin/memsaga) overwrote each other's hook command, and the
    // hooks of the machine that pulled the other path stopped running.
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    let settings = |bin: &str, a: u32| {
        format!(
            r#"{{"a":{a},"hooks":{{"Stop":[{{"hooks":[{{"type":"command","command":"{bin} hook"}},{{"type":"command","command":"{bin} report"}}]}},{{"hooks":[{{"type":"command","command":"/other/status.sh"}},{{"type":"command","command":"/usr/local/bin/memsaga-wrapper hook"}}]}}]}}}}"#
        )
    };
    let commands = |text: &str| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        v["hooks"]["Stop"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["hooks"].as_array().unwrap().clone())
            .map(|h| h["command"].as_str().unwrap().to_string())
            .collect()
    };
    let live = fx.claude.join("settings.json");
    write(&live, &settings("/opt/homebrew/bin/memsaga", 1));
    run(&fx, &["init", "--no-backfill"]);

    // The mirror holds one form; other tools' hooks are left as they are,
    // one whose name merely contains `memsaga` included.
    let mirrored = fs::read_to_string(fx.repo.join("claude/settings.json")).unwrap();
    assert_eq!(
        commands(&mirrored),
        [
            "$HOME/.cargo/bin/memsaga hook",
            "$HOME/.cargo/bin/memsaga report",
            "/other/status.sh",
            "/usr/local/bin/memsaga-wrapper hook"
        ],
        "{mirrored}"
    );
    assert!(
        fs::read_to_string(&live)
            .unwrap()
            .contains("/opt/homebrew/bin/memsaga hook"),
        "the live file keeps this machine's path"
    );

    // Registering another path on this machine is not a change to commit.
    let before = commits(&fx);
    write(&live, &settings("/usr/local/bin/memsaga", 1));
    hook(&fx, &stop("s1"));
    assert_eq!(commits(&fx), before, "a different binary path committed");

    // A change made on another machine arrives with that machine's form of
    // the commands; this machine keeps its own binary.
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/settings.json",
        Some(&settings("$HOME/.cargo/bin/memsaga", 2)),
    );
    run(&fx, &["sync"]);
    let text = fs::read_to_string(&live).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["a"], 2, "{text}");
    assert_eq!(
        commands(&text),
        [
            "/usr/local/bin/memsaga hook",
            "/usr/local/bin/memsaga report",
            "/other/status.sh",
            "/usr/local/bin/memsaga-wrapper hook"
        ],
        "{text}"
    );

    // A restore keeps it too.
    let first = git(&fx, &["rev-list", "--max-parents=0", "HEAD"])
        .lines()
        .last()
        .unwrap()
        .to_string();
    run(
        &fx,
        &["restore", "claude/settings.json", "--at", &first, "--yes"],
    );
    let text = fs::read_to_string(&live).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["a"], 1, "{text}");
    assert_eq!(commands(&text)[0], "/usr/local/bin/memsaga hook", "{text}");
}

#[test]
fn a_file_this_machine_never_had_is_kept_not_deleted_and_a_deletion_still_counts_once_seen() {
    // grimmerk/memsaga#22: a committed file in scope whose live copy was never
    // on this machine (here: committed straight into the clone, as a merge
    // from another machine would leave it) must not be recorded as deleted.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    write(
        &fx.repo.join("claude/hooks/elsewhere.sh"),
        "echo other machine\n",
    );
    git(&fx, &["add", "claude/hooks/elsewhere.sh"]);
    git(&fx, &["commit", "-q", "-m", "from another machine"]);
    // A commit memsaga did not make is taken like a merge: the new file
    // waits for the live side. Declining it (`--take live`) leaves it in the
    // repository only, the state this test is about.
    run(&fx, &["sweep"]);
    let v = status_json(&fx);
    assert!(
        v["incoming"]["claude/hooks/elsewhere.sh"].is_object(),
        "{v}"
    );
    run(
        &fx,
        &["sync", "--take", "live", "claude/hooks/elsewhere.sh"],
    );
    assert!(!fx.claude.join("hooks/elsewhere.sh").exists());
    write(&fx.claude.join("CLAUDE.md"), "# edited here\n");
    hook(&fx, &post_tool_use(&fx.claude.join("CLAUDE.md"), "s1"));
    hook(&fx, &stop("s1"));
    assert!(
        head_files(&fx)
            .iter()
            .any(|f| f == "claude/hooks/elsewhere.sh"),
        "the sweep deleted a file this machine never had"
    );
    let v = status_json(&fx);
    assert_eq!(
        v["absent"],
        serde_json::json!(["claude/hooks/elsewhere.sh"]),
        "{v}"
    );
    assert!(run(&fx, &["status"]).contains("not on this machine"));

    // Once it has been here, its absence is a deletion again.
    run(&fx, &["restore", "claude/hooks/elsewhere.sh", "-y"]);
    let live = fx.claude.join("hooks/elsewhere.sh");
    assert!(live.exists());
    hook(&fx, &stop("s2"));
    fs::remove_file(&live).unwrap();
    hook(&fx, &post_tool_use(&live, "s3"));
    hook(&fx, &stop("s3"));
    assert!(
        !head_files(&fx)
            .iter()
            .any(|f| f == "claude/hooks/elsewhere.sh"),
        "a deletion on a machine that had the file must still be committed"
    );
    assert_eq!(status_json(&fx)["absent"], serde_json::json!([]));
}

#[test]
fn a_machine_without_a_record_keeps_what_it_lacks_and_still_drops_what_it_excludes() {
    // A fresh clone, or a machine upgraded from a version without the record:
    // nothing says which files it ever had, so a file missing live is kept
    // (seeding the record from HEAD deleted it, grimmerk/memsaga#22), while
    // a copy whose live file is still there leaves on a new `exclude`.
    let old_excludes = "exclude_paths = [\"skills/synced\"]\n";
    let fx = fixture("turn", old_excludes);
    write(&fx.claude.join("skills/.trash/1/docx/SKILL.md"), "vendor\n");
    run(&fx, &["init", "--no-backfill"]);
    fs::remove_file(fx.repo.join(".git/memsaga/seen.json")).unwrap();
    fs::remove_file(fx.claude.join("hooks/x.sh")).unwrap();
    let cfg = fs::read_to_string(&fx.cfg).unwrap();
    fs::write(&fx.cfg, cfg.replace(old_excludes, "")).unwrap();
    // A preview reports the kept file too.
    run(&fx, &["diff"]);
    assert_eq!(
        status_json(&fx)["absent"],
        serde_json::json!(["claude/hooks/x.sh"])
    );
    run(&fx, &["sweep"]);
    let files = head_files(&fx);
    assert!(files.iter().any(|f| f == "claude/hooks/x.sh"), "{files:?}");
    assert!(
        !files.iter().any(|f| f.contains("skills/.trash")),
        "{files:?}"
    );
}

#[test]
fn a_folder_where_the_repository_has_a_link_is_never_written_through_and_prune_restores_the_link() {
    // grimmerk/memsaga#29: scripts/tool was a link into a skill when it was
    // committed; the repository stores it with the live target, so copying a
    // folder now found at scripts/tool into the repository wrote into the
    // live skill, and the next sweep committed the old copy.
    let fx = fixture("turn", "");
    let skill = fx.claude.join("skills/tool/scripts/a.cjs");
    write(&skill, "new\n");
    let link = fx.claude.join("scripts/tool");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../skills/tool/scripts", &link).unwrap();
    run(&fx, &["init", "--no-backfill"]);
    // As on a machine that still has the folder from before the link.
    fs::remove_file(&link).unwrap();
    write(&link.join("a.cjs"), "stale\n");
    write(&link.join("sub/b.cjs"), "stale\n");
    run(&fx, &["sweep"]);
    run(&fx, &["sweep"]);
    assert_eq!(fs::read_to_string(&skill).unwrap(), "new\n");
    assert!(!fx.claude.join("skills/tool/scripts/sub").exists());
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/tool/scripts/a.cjs"]),
        "new\n"
    );
    let v = status_json(&fx);
    assert_eq!(
        v["link_over_folder"],
        serde_json::json!(["claude/scripts/tool"])
    );
    let seen = fs::read_to_string(fx.repo.join(".git/memsaga/seen.json")).unwrap();
    assert!(!seen.contains("claude/scripts/tool/"), "{seen}");
    // An entry an older version put on the incoming list for such a path is
    // skipped, not settled through the link.
    write(
        &fx.repo.join(".git/memsaga/incoming.json"),
        r#"{"claude/scripts/tool/a.cjs":{"base":null,"from":"hand edit"}}"#,
    );
    let out = run(
        &fx,
        &["sync", "--take", "repo", "claude/scripts/tool/a.cjs"],
    );
    assert!(out.contains("inside a link in the repository"), "{out}");
    assert_eq!(fs::read_to_string(link.join("a.cjs")).unwrap(), "stale\n");
    assert_eq!(fs::read_to_string(&skill).unwrap(), "new\n");
    // `--take live` drops it without writing anything.
    run(
        &fx,
        &["sync", "--take", "live", "claude/scripts/tool/a.cjs"],
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&skill).unwrap(), "new\n");

    // restore --all lists the folder's files as not in the repository;
    // --prune moves them aside and the link comes back.
    let out = run(&fx, &["restore", "--all", "--yes"]);
    assert!(out.contains("scripts/tool/a.cjs"), "{out}");
    assert!(link.join("a.cjs").exists(), "listed only, without --prune");
    let out = run(&fx, &["restore", "--all", "--prune", "--yes"]);
    assert!(out.contains("moved 2 file(s)"), "{out}");
    assert!(
        out.contains("(once the folder is empty)"),
        "announced: {out}"
    );
    assert_eq!(
        fs::read_link(&link).unwrap(),
        fx.claude.join("skills/tool/scripts")
    );
    assert_eq!(fs::read_to_string(&skill).unwrap(), "new\n");
    let found = std::process::Command::new("find")
        .arg(fx.repo.join(".git/memsaga/stale"))
        .args(["-path", "*/claude/scripts/tool/a.cjs"])
        .output()
        .unwrap();
    let kept: Vec<String> = String::from_utf8_lossy(&found.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(kept.len(), 1, "moved aside, not deleted");
    assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "stale\n");
    // The second account's skills is a link to the first's: never walked
    // into, so the real skill files are not taken for leftovers.
    assert!(fx.claude.join("skills/foo/SKILL.md").exists());
    run(&fx, &["sweep"]);
    assert_eq!(status_json(&fx)["link_over_folder"], serde_json::json!([]));
    // An empty folder in the way holds nothing: the link comes back without
    // --prune.
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    run(&fx, &["restore", "--all", "--yes"]);
    assert!(
        fs::read_link(&link).is_ok(),
        "an empty folder blocked the link"
    );
}

#[test]
fn a_configured_folder_where_the_repository_has_a_link_keeps_the_link() {
    // grimmerk/memsaga#29 for a top-level entry: the second account's
    // `skills` is a link in the repository. A folder found there now is
    // reported, not committed over the link, and `--prune` brings the link
    // back even though the entry's own folder stays (emptied).
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let link = fx.work.join("skills");
    let target = fs::read_link(&link).unwrap();
    fs::remove_file(&link).unwrap();
    write(&link.join("foo/SKILL.md"), "stale\n");
    run(&fx, &["sweep"]);
    assert_eq!(
        git(&fx, &["ls-tree", "HEAD", "claude-work/skills"])
            .split_whitespace()
            .next(),
        Some("120000"),
        "the link was replaced"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("skills/foo/SKILL.md")).unwrap(),
        "skill\n"
    );
    assert_eq!(
        status_json(&fx)["link_over_folder"],
        serde_json::json!(["claude-work/skills"])
    );
    let out = run(&fx, &["restore", "--all", "--prune", "--yes"]);
    assert!(out.contains("moved 1 file(s)"), "{out}");
    assert_eq!(fs::read_link(&link).unwrap(), target);
}

#[test]
fn index_md_is_the_same_on_two_machines_and_restore_reports_a_narrower_config() {
    // grimmerk/memsaga#24 and #23: the index used to come from each machine's
    // live files, so a second machine rewrote it on every commit.
    let tmp = TempDir::new().unwrap();
    let a = Machine::new(tmp.path(), "alpha");
    let b = Machine::new(tmp.path(), "beta");
    let cfg = fs::read_to_string(&a.cfg).unwrap();
    write(
        &a.cfg,
        &cfg.replace(
            "push_min_interval_secs = 0\n",
            "push_min_interval_secs = 0\ndirs = [\"skills\", \"only-a\"]\n",
        ),
    );
    write(&a.claude.join("only-a/x.md"), "x\n");
    // Each machine's prompt history names a different folder for the same
    // memory name (git/webapp and git-webapp encode alike): the repository's
    // paths.json decides.
    write(
        &a.claude.join("history.jsonl"),
        &format!(
            "{{\"display\":\"hi\",\"project\":\"{}\"}}\n",
            a.home.join("git/webapp").display()
        ),
    );
    write(
        &b.claude.join("history.jsonl"),
        &format!(
            "{{\"display\":\"hi\",\"project\":\"{}\"}}\n",
            b.home.join("git-webapp").display()
        ),
    );
    write(&a.claude.join("skills/s/SKILL.md"), "s\n");
    let fact = a.memory_dir("git/webapp").join("fact.md");
    write(&fact, "fact\n");
    // An old file time: the index date comes from commits, not from it.
    fs::File::options()
        .write(true)
        .open(&fact)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
    a.run(&["init", "--no-backfill"]);
    let index = fs::read_to_string(a.repo.join("index.md")).unwrap();
    let today = String::from_utf8(
        std::process::Command::new("date")
            .args(["-u", "+%Y-%m-%d"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        index.contains(&format!("| {} |", today.trim())) && !index.contains("2001-"),
        "{index}"
    );
    assert!(index.contains("[only-a](claude/only-a)"), "{index}");
    assert!(index.contains("[~/git/webapp]"), "{index}");

    let origin = tmp.path().join("origin.git");
    plain_git(
        tmp.path(),
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    plain_git(
        &a.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    a.run(&["push"]);
    plain_git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            b.repo.to_str().unwrap(),
        ],
    );
    // beta's config does not have only-a, and its restored files carry
    // commit times rather than alpha's.
    let out = b.run(&["restore", "--all", "--yes"]);
    assert!(
        out.contains("in the repository, not in this machine's config (1): claude/only-a"),
        "{out}"
    );
    // Folders git does not track differ between clones: an empty one left
    // after a deletion, one holding only an empty project folder.
    fs::create_dir_all(b.repo.join("claude/leftover/sub")).unwrap();
    fs::create_dir_all(b.repo.join("claude/memory/HOME-git-ghost")).unwrap();
    // beta's own config differs (its paths, no only-a), so it commits
    // memsaga/config.toml; the index must not be in that commit.
    b.run(&["sweep"]);
    let touched = plain_git(&b.repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(
        !touched.contains("index.md"),
        "beta rewrote the index: {touched}"
    );
    assert_eq!(fs::read_to_string(b.repo.join("index.md")).unwrap(), index);
}

#[test]
fn after_a_merge_that_keeps_this_index_the_other_sides_projects_get_their_commit_date() {
    // grimmerk/memsaga#24: index rows carry their date from the previous
    // index; a conflict in index.md keeps this machine's copy, so a project
    // only the other machine changed must have its date looked up.
    let tmp = TempDir::new().unwrap();
    let a = Machine::new(tmp.path(), "alpha");
    let b = Machine::new(tmp.path(), "beta");
    write(&a.memory_dir("git/p").join("p.md"), "p\n");
    write(&a.memory_dir("git/q").join("q.md"), "q\n");
    a.run(&["init", "--no-backfill"]);
    let origin = tmp.path().join("origin.git");
    plain_git(
        tmp.path(),
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    plain_git(
        &a.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    a.run(&["push"]);
    plain_git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            b.repo.to_str().unwrap(),
        ],
    );
    b.run(&["restore", "--all", "--yes"]);
    b.run(&["sweep"]);
    // alpha changes p in a commit dated 2001; beta changes q. Both rewrite
    // neighbouring rows of index.md, which conflicts.
    write(&a.memory_dir("git/p").join("p.md"), "p2\n");
    let out = a
        .cmd()
        .env("GIT_COMMITTER_DATE", "2001-09-09T12:00:00")
        .arg("sweep")
        .output()
        .unwrap();
    assert!(out.status.success());
    a.run(&["push"]);
    write(&b.memory_dir("git/q").join("q.md"), "q2\n");
    b.run(&["sweep"]);
    b.run(&["sync"]);
    let index = fs::read_to_string(b.repo.join("index.md")).unwrap();
    let row = index
        .lines()
        .find(|l| l.contains("`HOME-git-p`"))
        .unwrap_or_default();
    assert!(row.contains("| 2001-09-09 |"), "{index}");
}

#[test]
fn a_root_with_nothing_left_in_the_repository_leaves_the_index() {
    // grimmerk/memsaga#24: the index describes the repository; a root whose
    // last file was deleted keeps no rows from an older index.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let index = fs::read_to_string(fx.repo.join("index.md")).unwrap();
    assert!(index.contains("## claude-work"), "{index}");
    for p in ["CLAUDE.md", "skills", "settings.json"] {
        let p = fx.work.join(p);
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir_all(&p).unwrap();
        } else {
            fs::remove_file(&p).unwrap();
        }
    }
    fs::remove_dir_all(fx.work.join("projects")).unwrap();
    run(&fx, &["sweep"]);
    // Including the skills link: deleting it is checked as one entry, not
    // as the files of the folder it points at.
    let left = git(&fx, &["ls-files", "claude-work"]);
    assert!(left.is_empty(), "{left}");
    assert_eq!(status_json(&fx)["absent"], serde_json::json!([]));
    let index = fs::read_to_string(fx.repo.join("index.md")).unwrap();
    assert!(!index.contains("claude-work"), "{index}");
}

#[test]
fn status_names_the_scripts_settings_json_runs_that_are_missing() {
    // grimmerk/memsaga#25: a restored settings.json carries hook
    // registrations, not the scripts they run.
    let fx = fixture("turn", "");
    write(
        &fx.claude.join("settings.json"),
        r#"{"hooks":{"Stop":[{"hooks":[
            {"type":"command","command":"$HOME/.claude/hooks/x.sh"},
            {"type":"command","command":"bash ~/.claude/hooks/gone.sh --flag"},
            {"type":"command","command":"~/.claude/hooks/dangling.sh;"},
            {"type":"command","command":"/bin/sh -c '[ -x \"$HOME/.tool/bridge\" ] && \"$HOME/.tool/bridge\"; exit 0'"},
            {"type":"command","command":"/bin/sh -c '[ !  -x \"$HOME/.tool/neg\" ] || \"$HOME/.tool/neg\"; [ -x $HOME/.tool/pre ] && $HOME/.tool/pre2'"}]}]},
          "statusLine":{"type":"command","command":"\"${CLAUDE_CONFIG_DIR}/status.sh\""}}"#,
    );
    // A link whose target is gone cannot run either.
    std::os::unix::fs::symlink("nowhere.sh", fx.claude.join("hooks/dangling.sh")).unwrap();
    run(&fx, &["init", "--no-backfill"]);
    let home = fx.claude.parent().unwrap();
    let out = cmd(&fx)
        .env("HOME", home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let scripts: Vec<&str> = v["missing_scripts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["script"].as_str().unwrap())
        .collect();
    assert_eq!(
        scripts,
        [
            "~/.claude/hooks/gone.sh",
            "~/.claude/hooks/dangling.sh",
            "$HOME/.tool/neg",
            "$HOME/.tool/pre2",
            "${CLAUDE_CONFIG_DIR}/status.sh"
        ],
        "{v}"
    );
    let out = cmd(&fx).env("HOME", home).arg("status").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout)
        .contains("runs ~/.claude/hooks/gone.sh, which is not on this machine"));
    // A config directory outside the home still has its own scripts checked.
    let elsewhere = TempDir::new().unwrap();
    let out = cmd(&fx)
        .env("HOME", elsewhere.path())
        .args(["status", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["missing_scripts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["script"] == "${CLAUDE_CONFIG_DIR}/status.sh"),
        "{v}"
    );
}

#[test]
fn restore_from_a_revision_in_the_old_layout_lists_no_memory_as_stale() {
    // Before 2026-09-18 memory lived at <label>/projects/<slug>/memory/;
    // restore reads that layout, so the stale list must too.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let name = git(&fx, &["ls-files", "claude/memory"])
        .lines()
        .next()
        .unwrap()
        .split('/')
        .nth(2)
        .unwrap()
        .to_string();
    git(
        &fx,
        &[
            "mv",
            &format!("claude/memory/{name}"),
            "claude/projects-old",
        ],
    );
    fs::create_dir_all(fx.repo.join("claude/projects/-h-git-a")).unwrap();
    git(
        &fx,
        &[
            "mv",
            "claude/projects-old",
            "claude/projects/-h-git-a/memory",
        ],
    );
    git(
        &fx,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "old layout",
        ],
    );
    let out = run(&fx, &["restore", "--all", "--at", "HEAD", "--yes"]);
    assert!(!out.contains("not in HEAD"), "{out}");
}

#[test]
fn restore_recreates_a_link_to_another_tools_folder_even_when_its_target_is_missing() {
    // grimmerk/memsaga#22: skipped, the missing link would be committed as a
    // deletion by the next sweep and removed on every machine.
    let fx = fixture("turn", "");
    let target = fx.claude.parent().unwrap().join(".agents/skills/tool");
    fs::create_dir_all(&target).unwrap();
    write(&target.join("SKILL.md"), "tool\n");
    let link = fx.claude.join("skills/tool");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../../.agents/skills/tool", &link).unwrap();
    run(&fx, &["init", "--no-backfill"]);
    assert!(head_files(&fx).iter().any(|f| f == "claude/skills/tool"));
    // A second machine: no link, and the tool's folder is not there either.
    fs::remove_file(&link).unwrap();
    fs::remove_dir_all(&target).unwrap();
    run(&fx, &["restore", "--all", "--at", "HEAD", "--yes"]);
    assert_eq!(
        fs::read_link(&link).unwrap(),
        target,
        "recreated with its stored target"
    );
    let before = commits(&fx);
    hook(&fx, &stop("s1"));
    assert_eq!(
        commits(&fx),
        before,
        "a restored link changes nothing in the repository"
    );
    assert!(head_files(&fx).iter().any(|f| f == "claude/skills/tool"));
}

#[test]
fn a_config_that_widens_the_scope_and_a_new_file_in_one_pull_reach_the_live_side() {
    // grimmerk/memsaga#22: another machine adds a folder to `dirs` and a file in
    // it. The merge must queue the file even though this machine's config
    // (until the pull writes the new one) does not cover it yet.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let cfg = fs::read_to_string(other.join("memsaga/config.toml")).unwrap();
    let dirs = "dirs = [\"skills\", \"commands\", \"agents\", \"agent-memory\", \"rules\", \"output-styles\", \"themes\", \"workflows\", \"hooks\", \"scripts\", \"notes\"]\n";
    write(&other.join("memsaga/config.toml"), &format!("{dirs}{cfg}"));
    write(&other.join("claude/notes/n.md"), "a note\n");
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-q", "-m", "notes folder"]);
    git_at(&other, &["push", "-q"]);
    run(&fx, &["sync"]);
    // The next turn runs with the new config; the file must not be taken for
    // deleted, and the next sync brings it live.
    hook(&fx, &stop("s1"));
    assert!(head_files(&fx).iter().any(|f| f == "claude/notes/n.md"));
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(fx.claude.join("notes/n.md")).unwrap(),
        "a note\n"
    );
}

#[test]
fn output_into_a_closed_pipe_ends_quietly_instead_of_panicking() {
    // grimmerk/memsaga#26: `memsaga log | head` used to panic with exit 101.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("memsaga"))
        .arg("log")
        .env("MEMSAGA_CONFIG", &fx.cfg)
        .env("CLAUDE_CONFIG_DIR", &fx.claude)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take()); // the reader is gone before memsaga writes
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(141), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}

fn hook_json(event: &str, session: &str, extra: &str) -> String {
    format!(
        "{{\"hook_event_name\":\"{event}\",\"session_id\":\"{session}\",\"cwd\":\"/h/git/a\"{extra}}}"
    )
}

fn pre_read(path: &Path, session: &str) -> String {
    hook_json(
        "PreToolUse",
        session,
        &format!(
            ",\"tool_name\":\"Read\",\"tool_input\":{{\"file_path\":\"{}\"}}",
            path.display()
        ),
    )
}

#[test]
fn session_start_pulls_and_tells_the_model_to_reread_claude_md() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# changed elsewhere\n"));
    let out = hook(&fx, &hook_json("SessionStart", "s1", ""));
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect(&out);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let notice = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    let live = fx.claude.join("CLAUDE.md");
    assert!(notice.contains(live.to_str().unwrap()), "{notice}");
    // The notice quotes the change and says the current file counts.
    assert!(notice.contains("only version that counts"), "{notice}");
    assert!(
        notice.contains("-# global") && notice.contains("+# changed elsewhere"),
        "{notice}"
    );
    assert_eq!(fs::read_to_string(&live).unwrap(), "# changed elsewhere\n");
    // Nothing new: no notice, no output.
    assert!(hook(&fx, &hook_json("SessionStart", "s2", ""))
        .trim()
        .is_empty());
}

#[test]
fn a_read_waits_only_for_its_own_changed_file() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("from origin\n"),
    );
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    // Reading another file does not pull.
    hook(&fx, &pre_read(&fx.claude.join("skills/foo/SKILL.md"), "s1"));
    hook(&fx, &pre_read(Path::new("/h/git/a/src/main.rs"), "s1"));
    assert_eq!(fs::read_to_string(&one).unwrap(), "fact\n");
    // Reading the changed file pulls first.
    hook(&fx, &pre_read(&one, "s1"));
    assert_eq!(fs::read_to_string(&one).unwrap(), "from origin\n");
    // The cached answer no longer says "moved", so the next prompt or read
    // does not pull (and fetch) again within the window.
    let v: serde_json::Value = serde_json::from_str(&run(&fx, &["pull", "--check"])).unwrap();
    assert_eq!(v["moved"], false, "{v}");
}

#[test]
fn a_prompt_names_changed_files_the_session_used() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    hook(&fx, &pre_read(&one, "s1"));
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("newer\n"));
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let out = hook(
        &fx,
        &hook_json("UserPromptSubmit", "s1", ",\"prompt\":\"go on\""),
    );
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect(&out);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    let notice = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(notice.contains(one.to_str().unwrap()), "{notice}");
    assert_eq!(fs::read_to_string(&one).unwrap(), "newer\n");
    // A session that never used the file is not told about it.
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("newest\n"));
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let out = hook(
        &fx,
        &hook_json("UserPromptSubmit", "s2", ",\"prompt\":\"hi\""),
    );
    assert!(out.trim().is_empty(), "{out}");
    assert_eq!(
        fs::read_to_string(&one).unwrap(),
        "newest\n",
        "still pulled"
    );
}

#[test]
fn a_diff_preview_of_a_file_that_keeps_changing_is_not_a_hand_edit() {
    // `memsaga diff` writes the live copy into the clone without committing.
    // When the live file changes again before the next sweep, that preview
    // copy matches neither HEAD nor the live file, and must still not be
    // taken for an edit made in the repository.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    let tick = || std::thread::sleep(std::time::Duration::from_millis(1100));
    tick();
    fs::write(&live, "fact v2\n").unwrap();
    run(&fx, &["diff"]);
    tick();
    fs::write(&live, "fact v3\n").unwrap();
    // A tool call on the file looks for a hand edit in the clone first.
    hook(&fx, &pre_tool("Edit", &live, "s1"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
    // And so does the next sweep.
    hook(&fx, &stop("s1"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "fact v3\n"
    );
    // A real hand edit after a preview is still caught.
    tick();
    fs::write(&live, "fact v4\n").unwrap();
    run(&fx, &["diff"]);
    tick();
    fs::write(
        fx.repo.join("claude/memory/-h-git-a/one.md"),
        "edited in the clone\n",
    )
    .unwrap();
    hook(&fx, &stop("s2"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(
        incoming["claude/memory/-h-git-a/one.md"].is_object(),
        "{incoming}"
    );
}

#[test]
fn a_live_file_deleted_after_a_diff_preview_stays_deleted() {
    // The preview copies a new live file into the clone; the live file is
    // then deleted. Taken for a hand edit, the copy would be kept and settled
    // back into the live tree, bringing the deleted file back.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/scratch.md");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(&live, "temporary\n").unwrap();
    run(&fx, &["diff"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::remove_file(&live).unwrap();
    hook(&fx, &stop("s1"));
    run(&fx, &["sync"]);
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
    assert!(!live.exists(), "the deleted live file came back");
    assert!(
        !head_files(&fx).iter().any(|f| f.ends_with("scratch.md")),
        "{:?}",
        head_files(&fx)
    );
}

#[test]
fn a_copy_memsaga_wrote_stays_its_own_after_a_touch() {
    // A preview copy rewritten with the same bytes later (`touch`, a
    // `git stash` and `pop`, a backup tool): content decides, so it is still
    // memsaga's own copy and the newer live file replaces it.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    let clone = fx.repo.join("claude/memory/-h-git-a/one.md");
    let tick = || std::thread::sleep(std::time::Duration::from_millis(1100));
    tick();
    fs::write(&live, "fact v2\n").unwrap();
    run(&fx, &["diff"]);
    tick();
    fs::write(&live, "fact v3\n").unwrap();
    tick();
    fs::write(&clone, "fact v2\n").unwrap();
    hook(&fx, &stop("s1"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "fact v3\n"
    );
}

#[test]
fn a_sweep_that_fails_after_mirroring_leaves_no_false_hand_edit() {
    // A preview of v2; the live file moves to v3; a sweep mirrors v3 and then
    // fails before committing; the live file moves to v4. Both copies left in
    // the clone were memsaga's own, so nothing may look like a hand edit.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    let tick = || std::thread::sleep(std::time::Duration::from_millis(1100));
    tick();
    fs::write(&live, "fact v2\n").unwrap();
    run(&fx, &["diff"]);
    tick();
    fs::write(&live, "fact v3\n").unwrap();
    let lock = fx.repo.join(".git/index.lock");
    write(&lock, "");
    let failed = cmd(&fx).args(["sweep"]).output().unwrap();
    assert!(
        !failed.status.success(),
        "the sweep should fail on index.lock"
    );
    fs::remove_file(&lock).unwrap();
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "fact v3\n",
        "the failed sweep had mirrored v3"
    );
    tick();
    fs::write(&live, "fact v4\n").unwrap();
    hook(&fx, &pre_tool("Edit", &live, "s1"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
    hook(&fx, &stop("s1"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "fact v4\n"
    );
}

#[test]
fn a_mirror_that_fails_part_way_still_records_what_it_wrote() {
    // The roots' copies are written, then the index cannot be: the mirror
    // stops with an error, and the copy it did write must still be known as
    // memsaga's own. (One file that cannot be read no longer stops it.)
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let live = fx.claude.join("projects/-h-git-a/memory/one.md");
    let tick = || std::thread::sleep(std::time::Duration::from_millis(1100));
    tick();
    fs::write(&live, "fact v2\n").unwrap();
    let index = fx.repo.join("index.md");
    fs::remove_file(&index).unwrap();
    write(&index.join("in-the-way"), "x\n");
    let failed = cmd(&fx).args(["sweep"]).output().unwrap();
    fs::remove_dir_all(&index).unwrap();
    git(&fx, &["checkout", "-q", "--", "index.md"]);
    assert!(!failed.status.success(), "writing the index should fail");
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "fact v2\n",
        "the first root was mirrored before the failure"
    );
    tick();
    fs::write(&live, "fact v3\n").unwrap();
    hook(&fx, &pre_tool("Edit", &live, "s1"));
    let incoming = status_json(&fx)["incoming"].clone();
    assert!(incoming.as_object().unwrap().is_empty(), "{incoming}");
}

fn pre_tool(tool: &str, path: &Path, session: &str) -> String {
    hook_json(
        "PreToolUse",
        session,
        &format!(
            ",\"tool_name\":\"{tool}\",\"tool_input\":{{\"file_path\":\"{}\"}}",
            path.display()
        ),
    )
}

/// The `permissionDecisionReason` of a PreToolUse answer, or None when it allowed.
fn denied(out: &str) -> Option<String> {
    let out = out.trim();
    if out.is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(out).expect(out);
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny", "{v}");
    Some(
        v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

#[test]
fn a_write_checks_origin_first_and_is_refused_on_text_it_would_undo() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    // Origin changes the file; no check has run yet on this machine, so a
    // Write must ask origin itself before it goes ahead.
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("from origin\n"),
    );
    let reason = denied(&hook(&fx, &pre_tool("Write", &one, "s1"))).expect("refused");
    assert!(reason.contains("Read it again"), "{reason}");
    assert_eq!(
        fs::read_to_string(&one).unwrap(),
        "from origin\n",
        "pulled first"
    );
    // After the pull nothing waits: the next Write goes ahead.
    assert_eq!(denied(&hook(&fx, &pre_tool("Write", &one, "s1"))), None);
    // An Edit is not refused: it fails on its own when its old text is gone.
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("newer\n"));
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    assert_eq!(denied(&hook(&fx, &pre_tool("Edit", &one, "s1"))), None);
    assert_eq!(fs::read_to_string(&one).unwrap(), "newer\n");
}

#[test]
fn a_write_to_a_file_with_an_unmergeable_origin_change_is_refused() {
    let fx = fixture("turn", "");
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("theirs\n"));
    // The same line changed and committed locally: the merge conflicts.
    write(&one, "ours\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let reason = denied(&hook(&fx, &pre_tool("Edit", &one, "s1"))).expect("refused");
    assert!(reason.contains("could not be merged"), "{reason}");
    assert_eq!(fs::read_to_string(&one).unwrap(), "ours\n");
    // A Read is never refused.
    assert_eq!(denied(&hook(&fx, &pre_tool("Read", &one, "s1"))), None);
}

#[test]
fn a_diff_preview_is_not_mistaken_for_a_hand_edit() {
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    run(&fx, &["init", "--no-backfill"]);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&one, "previewed\n");
    write(
        &fx.claude.join("settings.json"),
        "{\"a\": 3, \"model\": \"m\"}\n",
    );
    run(&fx, &["diff"]);
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "previewed\n"
    );
}

#[test]
fn a_merge_of_origin_has_a_memsaga_style_message() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# elsewhere\n"));
    write(
        &fx.claude.join("projects/-h-git-a/memory/one.md"),
        "local\n",
    );
    hook(&fx, &stop("s1"));
    run(&fx, &["push"]);
    let subject = git(&fx, &["log", "-1", "--format=%s"]);
    assert!(subject.starts_with("sync: merge origin/"), "{subject}");
}

#[test]
fn a_file_the_transcript_names_counts_as_used_by_the_session() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    // Read through Bash: no Read hook ran, but the transcript names the file.
    let transcript = fx.repo.parent().unwrap().join("s9.jsonl");
    write(
        &transcript,
        &format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":\"cat {}\"}}}}]}}}}\n",
            one.display()
        ),
    );
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("via bash\n"));
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let extra = format!(
        ",\"prompt\":\"go on\",\"transcript_path\":\"{}\"",
        transcript.display()
    );
    let out = hook(&fx, &hook_json("UserPromptSubmit", "s9", &extra));
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect(&out);
    let notice = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        notice.contains(one.to_str().unwrap()) && notice.contains("+via bash"),
        "{notice}"
    );
}

#[test]
fn the_notice_names_exactly_the_changed_files_the_transcript_names() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let home = fx.claude.parent().unwrap();
    let memory = fx.claude.join("projects/-h-git-a/memory");
    // One by its full path, one the way a shell command writes it, and two
    // that are not named: one beside them, one whose name goes on.
    for name in ["full.md", "tilde.md", "unnamed.md", "full.md.old.md"] {
        push_from_other(
            &other,
            &format!("claude/memory/-h-git-a/{name}"),
            Some("from elsewhere\n"),
        );
    }
    let transcript = home.join("s9.jsonl");
    write(
        &transcript,
        &format!(
            "{{\"text\":\"cat {}\"}}\n{{\"text\":\"cat ~/.claude/projects/-h-git-a/memory/tilde.md\"}}\n",
            memory.join("full.md").display()
        ),
    );
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let extra = format!(
        ",\"prompt\":\"go on\",\"transcript_path\":\"{}\"",
        transcript.display()
    );
    let out = cmd(&fx)
        .env("HOME", home)
        .arg("hook")
        .write_stdin(hook_json("UserPromptSubmit", "s9", &extra))
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let notice = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    let named: Vec<&str> = notice
        .split("memsaga: ")
        .filter_map(|part| part.split(" was changed elsewhere").next())
        .filter_map(|path| path.rsplit('/').next())
        .filter(|name| name.ends_with(".md"))
        .collect();
    assert_eq!(named, ["full.md", "tilde.md"], "{notice}");
}

#[test]
fn a_write_rechecks_an_answer_a_read_still_trusts() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("moved\n"));
    // An answer 30 s old: fresh for a Read (60 s), stale for a write (10 s).
    let cache = fx.repo.join(".git/memsaga/remote-check.json");
    let mut c: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    c["checked_at"] = serde_json::json!(now - 30);
    fs::write(&cache, c.to_string()).unwrap();
    hook(&fx, &pre_tool("Read", &one, "s1"));
    assert_eq!(
        fs::read_to_string(&one).unwrap(),
        "fact\n",
        "a Read trusts the answer"
    );
    hook(&fx, &pre_tool("Edit", &one, "s1"));
    assert_eq!(
        fs::read_to_string(&one).unwrap(),
        "moved\n",
        "an Edit checked again"
    );
}

#[test]
fn check_follows_hand_edits_branches_and_reports_a_path_that_waits_again() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, _other) = with_origin(&fx);
    let live = fx.claude.join("CLAUDE.md");
    let check = |args: &[&str]| -> serde_json::Value {
        let mut all = vec!["pull", "--check"];
        all.extend_from_slice(args);
        serde_json::from_str(&run(&fx, &all)).unwrap()
    };
    // A hand edit of the clone's copy makes the file affected.
    fs::write(fx.repo.join("claude/CLAUDE.md"), "# hand 1\n").unwrap();
    let v = check(&["--path", live.to_str().unwrap()]);
    assert_eq!(v["affected"], true, "{v}");
    // Reported once, settled, then waiting again: reported again.
    assert!(run(&fx, &["report"]).contains("memsaga sync"));
    run(&fx, &["pull"]);
    assert_eq!(fs::read_to_string(&live).unwrap(), "# hand 1\n");
    hook(&fx, &stop("s1"));
    // No report between the settle and the next wait: the same path must
    // still be announced. A hand edit is found by the next sweep that would
    // overwrite it.
    fs::write(fx.repo.join("claude/CLAUDE.md"), "# hand 2\n").unwrap();
    run(&fx, &["sweep"]);
    assert!(
        run(&fx, &["report"]).contains("memsaga sync"),
        "announced again"
    );
    // An answer about another branch is not reused.
    let first = check(&["--max-age", "600"]);
    git(&fx, &["checkout", "-q", "-b", "other-branch"]);
    let second = check(&["--max-age", "600"]);
    assert_ne!(first["checked_at"], serde_json::Value::Null);
    let cache: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(fx.repo.join(".git/memsaga/remote-check.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache["branch"], "other-branch", "{second}");
}

#[test]
fn a_mode_only_change_and_an_edit_before_the_first_sweep_are_kept() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // Origin makes a memory file executable, text unchanged.
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    git_at(
        &other,
        &[
            "update-index",
            "--chmod=+x",
            "claude/memory/-h-git-a/one.md",
        ],
    );
    git_at(&other, &["commit", "-q", "-m", "chmod"]);
    git_at(&other, &["push", "-q"]);
    run(&fx, &["sync"]);
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(fs::metadata(&one).unwrap().permissions().mode() & 0o111, 0);
    }
    // No sweep on record (as right after a clone): a hand edit is kept.
    fs::remove_file(fx.repo.join(".git/memsaga/last-sweep")).unwrap();
    fs::write(
        fx.repo.join("claude/CLAUDE.md"),
        "# before the first sweep\n",
    )
    .unwrap();
    run(&fx, &["sweep"]);
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/CLAUDE.md")).unwrap(),
        "# before the first sweep\n"
    );
    assert!(status_json(&fx)["incoming"]["claude/CLAUDE.md"].is_object());
}

#[test]
fn a_new_file_from_origin_honours_the_umask() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/private.md",
        Some("secret\n"),
    );
    let bin = assert_cmd::cargo::cargo_bin("memsaga");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg("umask 077 && exec \"$0\" sync")
        .arg(&bin)
        .env("MEMSAGA_CONFIG", &fx.cfg)
        .env("CLAUDE_CONFIG_DIR", &fx.claude)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    use std::os::unix::fs::PermissionsExt;
    let p = fx.claude.join("projects/-h-git-a/memory/private.md");
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn an_unreachable_origin_and_repo_spelled_paths_do_not_break_the_hooks() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // The config file by its repository path.
    let v: serde_json::Value = serde_json::from_str(&run(
        &fx,
        &["pull", "--check", "--path", "memsaga/config.toml"],
    ))
    .unwrap();
    assert_eq!(v["affected"], false, "{v}");
    // Origin unreachable: a write's check logs it and goes on.
    git(&fx, &["remote", "add", "origin", "/nonexistent/origin.git"]);
    let one = fx.claude.join("projects/-h-git-a/memory/one.md");
    assert_eq!(denied(&hook(&fx, &pre_tool("Edit", &one, "s1"))), None);
    let log = fs::read_to_string(fx.repo.join(".git/memsaga/memsaga.log")).unwrap();
    assert!(log.contains("remote check: ls-remote failed"), "{log}");
    assert!(!log.contains("PreToolUse: error"), "{log}");
}

#[test]
fn a_failed_resolution_of_a_generated_conflict_leaves_no_merge_behind() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "index.md", Some("rewritten elsewhere\n"));
    write(&fx.claude.join("projects/-h-git-c/memory/c.md"), "c\n");
    hook(&fx, &stop("s1"));
    // A pre-commit hook that refuses merge commits only.
    let hook_path = fx.repo.join(".git/hooks/pre-commit");
    write(
        &hook_path,
        "#!/bin/sh\n[ -f \"$(git rev-parse --git-dir)/MERGE_HEAD\" ] && exit 1\nexit 0\n",
    );
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _ = cmd(&fx).arg("push").output().unwrap();
    assert!(!fx.repo.join(".git/MERGE_HEAD").exists(), "left mid-merge");
    git(&fx, &["diff", "--quiet", "--cached"]);
}

#[test]
fn reinstall_updates_memsagas_entries_in_place() {
    let fx = fixture("turn", "");
    let settings = fx.claude.join("settings.json");
    let root = fx.claude.to_str().unwrap();
    run(
        &fx,
        &["install", "--root", root, "--bin", "/opt/old/memsaga"],
    );
    // Copies accumulated by older installs from other paths: one alone in
    // its entry, one sharing an entry with a foreign hook.
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    v["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(
            { "hooks": [{ "type": "command", "command": "/opt/other/memsaga hook" }] }
        ));
    v["hooks"]["SessionEnd"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({ "hooks": [
            { "type": "command", "command": "/opt/other/memsaga hook" },
            { "type": "command", "command": "echo foreign" }
        ] }));
    fs::write(&settings, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    run(
        &fx,
        &[
            "install",
            "--root",
            root,
            "--bin",
            "$HOME/.cargo/bin/memsaga",
        ],
    );
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    let end: Vec<&str> = v["hooks"]["SessionEnd"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["hooks"].as_array().unwrap().iter())
        .filter_map(|h| h["command"].as_str())
        .collect();
    assert_eq!(end, ["$HOME/.cargo/bin/memsaga hook", "echo foreign"]);
    assert!(
        v["hooks"]
            .as_object()
            .unwrap()
            .values()
            .flat_map(|l| l.as_array().unwrap())
            .all(|e| !e["hooks"].as_array().unwrap().is_empty()),
        "an entry left with no hooks: {v}"
    );
    for (event, entries) in v["hooks"].as_object().unwrap() {
        let cmds: Vec<&str> = entries
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| e["hooks"].as_array().unwrap().iter())
            .filter_map(|h| h["command"].as_str())
            .filter(|c| c.contains("memsaga"))
            .collect();
        assert!(
            cmds.iter()
                .all(|c| c.starts_with("$HOME/.cargo/bin/memsaga ")),
            "{event}: {cmds:?}"
        );
        let hooks = cmds.iter().filter(|c| c.ends_with(" hook")).count();
        assert!(
            hooks <= 1,
            "{event} has {hooks} memsaga hook entries: {cmds:?}"
        );
    }
    let stop: Vec<&str> = v["hooks"]["Stop"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["hooks"].as_array().unwrap().iter())
        .filter_map(|h| h["command"].as_str())
        .collect();
    assert_eq!(stop.len(), 2, "{stop:?}");
}

/// One machine of a two-machine test: its own home (HOME), Claude config
/// directory and clone, so names that depend on the home differ between them.
struct Machine {
    home: PathBuf,
    claude: PathBuf,
    repo: PathBuf,
    cfg: PathBuf,
}

/// Claude Code's live name for a directory: every non-alphanumeric ASCII
/// character becomes `-`.
fn live_name(p: &Path) -> String {
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

impl Machine {
    fn new(base: &Path, name: &str) -> Machine {
        let home = base.join(name);
        let claude = home.join(".claude");
        let repo = home.join("memories");
        let cfg = home.join("memsaga.toml");
        write(&claude.join("CLAUDE.md"), "# global\n");
        write(
            &cfg,
            &format!(
                "repo = \"{}\"\npush_min_interval_secs = 0\n[[roots]]\npath = \"{}\"\nlabel = \"claude\"\n",
                repo.display(),
                claude.display()
            ),
        );
        Machine {
            home,
            claude,
            repo,
            cfg,
        }
    }

    fn memory_dir(&self, project: &str) -> PathBuf {
        self.claude
            .join("projects")
            .join(live_name(&self.home.join(project)))
            .join("memory")
    }

    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("memsaga").unwrap();
        c.env("HOME", &self.home)
            .env("MEMSAGA_CONFIG", &self.cfg)
            .env("CLAUDE_CONFIG_DIR", &self.claude)
            .env("MEMSAGA_NO_GITHUB_API", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "memsaga {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }
}

fn plain_git(dir: &Path, args: &[&str]) -> String {
    git_at(dir, args)
}

#[test]
fn two_machines_with_different_homes_share_a_projects_memory() {
    let tmp = TempDir::new().unwrap();
    // Names that do not prefix each other, or the ambiguity check would
    // (rightly) keep live names.
    let a = Machine::new(tmp.path(), "alpha");
    let b = Machine::new(tmp.path(), "beta");
    write(&a.memory_dir("git/webapp").join("fact.md"), "from alpha\n");
    // A project outside home keeps its live name.
    let outside = a.claude.join("projects/-opt-tool/memory");
    write(&outside.join("o.md"), "outside\n");
    a.run(&["init", "--no-backfill"]);
    let files = plain_git(&a.repo, &["ls-files"]);
    assert!(
        files.contains("claude/memory/HOME-git-webapp/fact.md"),
        "{files}"
    );
    assert!(files.contains("claude/memory/-opt-tool/o.md"), "{files}");
    let paths = fs::read_to_string(a.repo.join("paths.json")).unwrap();
    assert!(
        !paths.contains("alpha"),
        "paths.json must not name the home: {paths}"
    );

    // Machine beta clones it and restores: the memory lands under beta's own
    // live name for the same project.
    let origin = tmp.path().join("origin.git");
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap()
        .success());
    plain_git(
        &a.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    a.run(&["push"]);
    assert!(std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&b.repo)
        .status()
        .unwrap()
        .success());
    b.run(&["restore", "--all", "--yes"]);
    let on_b = b.memory_dir("git/webapp").join("fact.md");
    assert_eq!(fs::read_to_string(&on_b).unwrap(), "from alpha\n");

    // An edit on beta reaches alpha through the shared directory.
    write(&on_b, "from beta\n");
    b.run(&["sync"]);
    a.run(&["sync"]);
    assert_eq!(
        fs::read_to_string(a.memory_dir("git/webapp").join("fact.md")).unwrap(),
        "from beta\n"
    );
    let files = plain_git(&a.repo, &["ls-files"]);
    assert!(
        !files.contains("beta"),
        "one directory, no second copy: {files}"
    );
}

#[test]
fn live_names_from_before_are_renamed_once_and_stay_restorable() {
    let tmp = TempDir::new().unwrap();
    let m = Machine::new(tmp.path(), "gamma");
    let live = m.memory_dir("git/app").join("note.md");
    write(&live, "v1\n");
    // The prompt history resolves the project's path, which the older
    // paths.json stored absolute.
    let history = m.claude.join("history.jsonl");
    write(
        &history,
        &format!(
            "{{\"display\":\"hi\",\"project\":\"{}\"}}\n",
            m.home.join("git/app").display()
        ),
    );
    // As an older memsaga left it: run with a HOME that does not contain the
    // project, so the name is the live one.
    init_with_live_names(&m, tmp.path());
    let old_name = live_name(&m.home.join("git/app"));
    let paths = fs::read_to_string(m.repo.join("paths.json")).unwrap();
    assert!(
        paths.contains(&old_name) && paths.contains("gamma"),
        "{paths}"
    );
    // The history is gone by the time of the rename: paths.json is the
    // only source left.
    fs::remove_file(&history).unwrap();
    let files = plain_git(&m.repo, &["ls-files"]);
    assert!(
        files.contains(&format!("claude/memory/{old_name}/note.md")),
        "{files}"
    );
    let before = plain_git(&m.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // A root missing on this machine, with a directory still under a live
    // name: nothing can rename it here, so it is neither counted nor a reason
    // to sweep.
    let mut cfg_text = fs::read_to_string(&m.cfg).unwrap();
    cfg_text.push_str(&format!(
        "[[roots]]\npath = \"{}\"\nlabel = \"claude-work\"\n",
        m.home.join(".claude-work").display()
    ));
    fs::write(&m.cfg, cfg_text).unwrap();
    let stray = format!(
        "claude-work/memory/{}/x.md",
        live_name(&m.home.join("git/other"))
    );
    write(&m.repo.join(&stray), "x\n");
    plain_git(&m.repo, &["add", "--", &stray]);
    plain_git(&m.repo, &["commit", "-qm", "other machine"]);
    // The next Stop with the real home renames the directory, with no live change.
    let out = m
        .cmd()
        .arg("hook")
        .write_stdin(stop("s1"))
        .output()
        .unwrap();
    assert!(out.status.success());
    let files = plain_git(&m.repo, &["ls-files"]);
    assert!(
        files.contains("claude/memory/HOME-git-app/note.md"),
        "{files}"
    );
    assert!(files.contains(&stray), "{files}");
    assert!(!files.contains(&old_name), "{files}");
    let subject = plain_git(&m.repo, &["log", "-1", "--format=%s"]);
    assert!(
        subject.starts_with("layout: 1 memory directories renamed"),
        "{subject}"
    );
    let log = plain_git(
        &m.repo,
        &[
            "log",
            "--follow",
            "--format=%h",
            "--",
            "claude/memory/HOME-git-app/note.md",
        ],
    );
    assert_eq!(log.lines().count(), 2, "history follows the rename: {log}");
    // The old paths.json held the absolute path; it comes back home-relative.
    let paths = fs::read_to_string(m.repo.join("paths.json")).unwrap();
    assert!(
        paths.contains("\"HOME-git-app\": \"~/git/app\"") && !paths.contains("gamma"),
        "{paths}"
    );
    // An old revision is still restorable by the new path.
    write(&live, "v2\n");
    m.run(&[
        "restore",
        "claude/memory/HOME-git-app/note.md",
        "--at",
        &before,
        "--yes",
    ]);
    assert_eq!(fs::read_to_string(&live).unwrap(), "v1\n");
}

/// A machine whose repository still has live names, as an older memsaga
/// left them: init with a HOME that does not contain the project.
fn init_with_live_names(m: &Machine, base: &Path) {
    let out = m
        .cmd()
        .env("HOME", base.join("elsewhere"))
        .args(["init", "--no-backfill"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_waiting_file_moves_with_the_rename_and_still_reaches_the_live_file() {
    let tmp = TempDir::new().unwrap();
    let m = Machine::new(tmp.path(), "delta");
    let live = m.memory_dir("git/app").join("note.md");
    write(&live, "v1\n");
    init_with_live_names(&m, tmp.path());
    let old_name = live_name(&m.home.join("git/app"));
    // A hand edit in the repository, recorded by a sweep while the names are
    // still live ones: an incoming entry under the old name.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    write(
        &m.repo.join(format!("claude/memory/{old_name}/note.md")),
        "edited in the repo\n",
    );
    let out = m
        .cmd()
        .env("HOME", tmp.path().join("elsewhere"))
        .args(["sweep"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(
        &m.cmd()
            .env("HOME", tmp.path().join("elsewhere"))
            .args(["status", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        v["incoming"][format!("claude/memory/{old_name}/note.md")].is_object(),
        "{v}"
    );
    // The renaming Stop must carry the edit to the new name, not prune it.
    let out = m
        .cmd()
        .arg("hook")
        .write_stdin(stop("s1"))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        fs::read_to_string(m.repo.join("claude/memory/HOME-git-app/note.md")).unwrap(),
        "edited in the repo\n"
    );
    m.run(&["sync"]);
    assert_eq!(fs::read_to_string(&live).unwrap(), "edited in the repo\n");
}

#[test]
fn an_old_revision_from_another_home_is_restorable_by_the_new_name() {
    let tmp = TempDir::new().unwrap();
    let a = Machine::new(tmp.path(), "alpha");
    let b = Machine::new(tmp.path(), "beta");
    write(&a.memory_dir("git/app").join("note.md"), "v1\n");
    init_with_live_names(&a, tmp.path());
    let before = plain_git(&a.repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    a.run(&["sweep"]); // renames to HOME-git-app
    write(&a.memory_dir("git/app").join("note.md"), "v2\n");
    a.run(&["sweep"]);
    let origin = tmp.path().join("origin.git");
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap()
        .success());
    plain_git(
        &a.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    a.run(&["push"]);
    assert!(std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&b.repo)
        .status()
        .unwrap()
        .success());
    // At `before` the file was under alpha's live name, which beta cannot
    // compute from its own home: found through the rename in history.
    b.run(&[
        "restore",
        "claude/memory/HOME-git-app/note.md",
        "--at",
        &before,
        "--yes",
    ]);
    assert_eq!(
        fs::read_to_string(b.memory_dir("git/app").join("note.md")).unwrap(),
        "v1\n"
    );
}

#[test]
fn an_ambiguous_home_prefix_keeps_live_names() {
    let tmp = TempDir::new().unwrap();
    let m = Machine::new(tmp.path(), "delta");
    // A sibling whose live name starts like a path under delta's home.
    fs::create_dir_all(tmp.path().join("delta-old")).unwrap();
    write(&m.memory_dir("git/app").join("n.md"), "n\n");
    m.run(&["init", "--no-backfill"]);
    let files = plain_git(&m.repo, &["ls-files"]);
    let live = live_name(&m.home.join("git/app"));
    assert!(
        files.contains(&format!("claude/memory/{live}/n.md")),
        "{files}"
    );
}

/// A new user before `memsaga init`: a home directory with a Claude Code
/// config directory and no memsaga config file, so memsaga reads the default
/// path `~/.config/memsaga/config.toml` and discovers `~/.claude` itself.
struct NewUser {
    _tmp: TempDir,
    home: PathBuf,
}

impl NewUser {
    fn new(folders: &[&str]) -> NewUser {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        write(&home.join(".claude/CLAUDE.md"), "# global\n");
        for f in folders {
            fs::create_dir_all(home.join(f)).unwrap();
        }
        NewUser { _tmp: tmp, home }
    }

    fn cfg(&self) -> PathBuf {
        self.home.join(".config/memsaga/config.toml")
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        self.output_with_repo_env(None, args)
    }

    /// As `output`, with `MEMSAGA_REPO` set when `repo_env` is given.
    fn output_with_repo_env(&self, repo_env: Option<&Path>, args: &[&str]) -> std::process::Output {
        self.command(repo_env).args(args).output().unwrap()
    }

    /// Run one hook event, as Claude Code would.
    fn hook(&self, json: &str) -> std::process::Output {
        self.command(None)
            .arg("hook")
            .write_stdin(json.to_string())
            .output()
            .unwrap()
    }

    fn command(&self, repo_env: Option<&Path>) -> Command {
        let mut c = Command::cargo_bin("memsaga").unwrap();
        c.env("HOME", &self.home)
            .env_remove("MEMSAGA_CONFIG")
            .env_remove("MEMSAGA_REPO")
            .env_remove("MEMSAGA_ROOTS")
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("MEMSAGA_NO_GITHUB_API", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        if let Some(r) = repo_env {
            c.env("MEMSAGA_REPO", r);
        }
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.output(args);
        assert!(
            out.status.success(),
            "memsaga {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// The `repo` line `memsaga config` prints: the effective location.
    fn effective_repo(&self) -> String {
        self.run(&["config"])
            .lines()
            .find(|l| l.starts_with("repo = "))
            .unwrap_or_default()
            .to_string()
    }
}

#[test]
fn init_puts_the_repository_in_an_existing_code_folder_and_records_it() {
    let u = NewUser::new(&["code", "Projects"]);
    let code = u.home.join("code/memories");
    let dry = u.run(&["init", "--no-backfill", "--dry-run"]);
    assert!(
        dry.contains(&format!("repo: {}", code.display())) && dry.contains("would record"),
        "{dry}"
    );
    assert!(
        !u.cfg().exists() && !code.exists(),
        "a dry run writes nothing"
    );

    u.run(&["init", "--no-backfill"]);
    assert!(code.join(".git").is_dir());
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert!(cfg.contains("repo = \"~/code/memories\"\n"), "{cfg}");
    // A code folder made later, earlier in the search order, moves nothing.
    fs::create_dir_all(u.home.join("git")).unwrap();
    assert!(u.effective_repo().contains(&code.display().to_string()));
}

/// Run memsaga as a session whose Claude Code uses `dir` (CLAUDE_CONFIG_DIR).
fn with_config_dir(u: &NewUser, dir: &Path, args: &[&str]) -> String {
    let out = u
        .command(None)
        .env("CLAUDE_CONFIG_DIR", dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "memsaga {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn init_adds_and_records_the_claude_config_dir_folder() {
    // Root discovery does not read CLAUDE_CONFIG_DIR: with Claude Code's
    // config only in a folder of its own, init found no root and install
    // registered no hook (grimmerk/memsaga#42).
    let u = NewUser::new(&["git"]);
    fs::remove_dir_all(u.home.join(".claude")).unwrap();
    let mine = u.home.join("cc-config");
    write(&mine.join("CLAUDE.md"), "# mine\n");
    write(&mine.join("projects/-x/memory/a.md"), "a\n");

    let dry = with_config_dir(&u, &mine, &["init", "--no-backfill", "--dry-run"]);
    assert!(
        dry.contains("is CLAUDE_CONFIG_DIR; init would record all roots"),
        "{dry}"
    );
    assert!(dry.contains("root cc-config ("), "{dry}");
    assert!(!u.cfg().exists(), "a dry run writes nothing");

    with_config_dir(&u, &mine, &["init", "--no-backfill"]);
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert!(
        cfg.contains("[[roots]]\npath = \"~/cc-config\"\nlabel = \"cc-config\"\n"),
        "{cfg}"
    );
    let repo = u.home.join("git/memories");
    assert!(repo.join("cc-config/CLAUDE.md").is_file());
    assert!(repo.join("cc-config/memory/-x/a.md").is_file());

    let out = with_config_dir(&u, &mine, &["install"]);
    assert!(out.contains("hooks registered"), "{out}");
    assert!(mine.join("settings.json").is_file());
    // Recorded, so a session without the variable sees the same root.
    let status = u.run(&["status"]);
    assert!(status.contains("root cc-config:"), "{status}");
    assert!(!status.contains("CLAUDE_CONFIG_DIR is"), "{status}");
}

#[test]
fn init_records_claude_config_dir_beside_the_default_root() {
    let u = NewUser::new(&["git"]);
    let mine = u.home.join(".config/claude");
    write(&mine.join("CLAUDE.md"), "# mine\n");
    with_config_dir(&u, &mine, &["init", "--no-backfill"]);
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    // Listing roots turns discovery off, so ~/.claude is recorded too, and
    // the second folder named `claude` gets a label of its own.
    assert!(
        cfg.contains("path = \"~/.claude\"\nlabel = \"claude\"\n"),
        "{cfg}"
    );
    assert!(
        cfg.contains("path = \"~/.config/claude\"\nlabel = \"claude-2\"\n"),
        "{cfg}"
    );
    let repo = u.home.join("git/memories");
    assert!(repo.join("claude/CLAUDE.md").is_file());
    assert!(repo.join("claude-2/CLAUDE.md").is_file());
}

#[test]
fn init_leaves_the_config_alone_when_claude_config_dir_is_a_root() {
    let u = NewUser::new(&["git"]);
    // With a trailing slash: still the same folder as the root.
    let dot = PathBuf::from(format!("{}/", u.home.join(".claude").display()));
    let out = with_config_dir(&u, &dot, &["init", "--no-backfill"]);
    assert!(!out.contains("CLAUDE_CONFIG_DIR"), "{out}");
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert!(!cfg.contains("[[roots]]"), "{cfg}");
}

#[test]
fn install_and_status_warn_about_an_unlisted_claude_config_dir() {
    let u = NewUser::new(&["git"]);
    u.run(&["init", "--no-backfill"]);
    let mine = u.home.join("cc-config");
    fs::create_dir_all(&mine).unwrap();
    let out = with_config_dir(&u, &mine, &["install"]);
    assert!(out.contains("CLAUDE_CONFIG_DIR is "), "{out}");
    assert!(
        out.contains("path = \"~/.claude\"\nlabel = \"claude\"\n"),
        "{out}"
    );
    assert!(
        out.contains("path = \"~/cc-config\"\nlabel = \"cc-config\""),
        "{out}"
    );
    assert!(
        !mine.join("settings.json").exists(),
        "nothing written there"
    );
    let status = with_config_dir(&u, &mine, &["status"]);
    assert!(status.contains("CLAUDE_CONFIG_DIR is "), "{status}");
    let config = with_config_dir(&u, &mine, &["config"]);
    assert!(config.contains("CLAUDE_CONFIG_DIR is "), "{config}");
}

#[test]
fn init_records_nothing_while_memsaga_roots_is_set_even_empty() {
    let u = NewUser::new(&["git"]);
    let mine = u.home.join("cc-config");
    write(&mine.join("CLAUDE.md"), "# mine\n");
    let out = u
        .command(None)
        .env("CLAUDE_CONFIG_DIR", &mine)
        .env("MEMSAGA_ROOTS", "")
        .args(["init", "--no-backfill"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert!(!cfg.contains("[[roots]]"), "{cfg}");
}

#[test]
fn init_leaves_an_explicit_empty_roots_list_alone() {
    // `roots = []` is the user's own choice: init must not fail on it, nor
    // write [[roots]] after it; the warning says what to add.
    let u = NewUser::new(&["git"]);
    write(&u.cfg(), "roots = []\n");
    let mine = u.home.join("cc-config");
    write(&mine.join("CLAUDE.md"), "# mine\n");
    let out = with_config_dir(&u, &mine, &["init", "--no-backfill"]);
    assert!(!out.contains("init records all roots"), "{out}");
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert!(!cfg.contains("[[roots]]"), "{cfg}");
    let status = with_config_dir(&u, &mine, &["status"]);
    assert!(status.contains("CLAUDE_CONFIG_DIR is "), "{status}");
}

#[test]
fn dry_run_counts_only_the_files_init_imports() {
    // claude.ai-synced skills live under skills/synced, excluded by default:
    // the dry run counted them while init imported none.
    let u = NewUser::new(&["git"]);
    write(&u.home.join(".claude/skills/mine/SKILL.md"), "mine\n");
    for i in 0..3 {
        write(
            &u.home.join(format!(".claude/skills/synced/s{i}/SKILL.md")),
            "synced\n",
        );
    }
    write(&u.home.join(".claude/skills/mine/.DS_Store"), "x");
    let dry = u.run(&["init", "--no-backfill", "--dry-run"]);
    assert!(dry.contains("skills/  (1 files)"), "{dry}");
    assert!(dry.contains("total: 1 files"), "{dry}");

    u.run(&["init", "--no-backfill"]);
    let repo = u.home.join("git/memories");
    let out = std::process::Command::new("git")
        .args(["-C", &repo.to_string_lossy(), "ls-files", "claude/skills"])
        .output()
        .unwrap();
    let files = String::from_utf8_lossy(&out.stdout);
    assert_eq!(files.lines().count(), 1, "{files}");
}

#[test]
fn init_records_repo_given_by_flag_and_refuses_one_that_contradicts_the_file() {
    let u = NewUser::new(&["git"]);
    write(&u.cfg(), "# mine\nreporter = false\n");
    u.run(&["init", "--no-backfill", "--repo", "~/notes/history"]);
    assert!(u.home.join("notes/history/.git").is_dir());
    let cfg = fs::read_to_string(u.cfg()).unwrap();
    assert_eq!(
        cfg,
        "repo = \"~/notes/history\"\n# mine\nreporter = false\n"
    );

    let out = u.output(&["init", "--no-backfill", "--repo", "~/elsewhere"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already sets repo"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(u.cfg()).unwrap(), cfg);
    assert!(!u.home.join("elsewhere").exists());

    // MEMSAGA_REPO overrides the file for one run, but does not hide the conflict.
    let out = u.output_with_repo_env(
        Some(&u.home.join("scratch")),
        &["init", "--no-backfill", "--repo", "~/elsewhere"],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already sets repo"));
    assert!(!u.home.join("elsewhere").exists());
}

#[test]
fn without_a_config_an_existing_repository_wins_and_the_fallback_is_home() {
    // A data repository made earlier, whose config file is gone since: it is
    // found again, ahead of an empty code folder earlier in the order.
    let u = NewUser::new(&["code", "src"]);
    u.run(&["init", "--no-backfill", "--repo", "~/src/memories"]);
    fs::remove_file(u.cfg()).unwrap();
    assert!(u
        .effective_repo()
        .contains(&u.home.join("src/memories").display().to_string()));

    // A fresh clone of a data repository on another machine, never used by
    // memsaga there: still recognised, by its paths.json and .gitattributes.
    let other = NewUser::new(&["git", "code"]);
    std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(u.home.join("src/memories"))
        .arg(other.home.join("code/memories"))
        .status()
        .unwrap();
    assert!(other
        .effective_repo()
        .contains(&other.home.join("code/memories").display().to_string()));

    let bare = NewUser::new(&[]);
    assert!(bare
        .effective_repo()
        .contains(&bare.home.join("memories").display().to_string()));
}

#[test]
fn init_never_takes_over_an_unrelated_folder_called_memories() {
    // Someone's own project that happens to have the name, and even a
    // paths.json of its own (a common file name).
    let u = NewUser::new(&["code"]);
    let theirs = u.home.join("code/memories");
    write(&theirs.join("photos.txt"), "album\n");
    write(&theirs.join("paths.json"), "{}\n");
    git_at(&theirs, &["init", "-q"]);
    git_at(&theirs, &["add", "photos.txt", "paths.json"]);
    git_at(&theirs, &["commit", "-q", "-m", "their work"]);

    let out = u.output(&["init", "--no-backfill"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("memsaga did not create") && err.contains("--repo"),
        "{err}"
    );
    assert_eq!(
        git_at(&theirs, &["rev-list", "--count", "HEAD"]).trim(),
        "1"
    );
    assert!(!u.cfg().exists());

    u.run(&["init", "--no-backfill", "--repo", "~/data/memories"]);
    assert!(u.home.join("data/memories/.git").is_dir());
    assert_eq!(
        git_at(&theirs, &["rev-list", "--count", "HEAD"]).trim(),
        "1"
    );
}

#[test]
fn before_init_hooks_and_commands_never_write_into_a_folder_that_is_not_a_data_repository() {
    // Hooks installed, init not run yet (or the config file lost), and the
    // search lands on someone else's project.
    let u = NewUser::new(&["code"]);
    let theirs = u.home.join("code/memories");
    write(&theirs.join("notes.txt"), "theirs\n");
    git_at(&theirs, &["init", "-q"]);
    git_at(&theirs, &["add", "notes.txt"]);
    git_at(&theirs, &["commit", "-q", "-m", "their work"]);

    let claude_md = u.home.join(".claude/CLAUDE.md");
    write(&claude_md, "# global, edited\n");
    for json in [post_tool_use(&claude_md, "s1"), stop("s1")] {
        let out = u.hook(&json);
        assert!(out.status.success(), "a hook never fails a turn");
    }
    let out = u.output(&["diff", "--stat"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no memsaga data repository"));

    assert_eq!(
        git_at(&theirs, &["rev-list", "--count", "HEAD"]).trim(),
        "1"
    );
    assert_eq!(git_at(&theirs, &["status", "--porcelain"]).trim(), "");
    assert!(
        !theirs.join(".git/memsaga").exists(),
        "no mark that init would later trust"
    );
}

#[test]
fn init_uses_a_git_repository_you_named_but_never_a_folder_of_other_files() {
    // A clone of a new GitHub repository with a README, named in the config.
    let u = NewUser::new(&["git"]);
    let clone = u.home.join("git/memories");
    write(&clone.join("README.md"), "# memories\n");
    git_at(&clone, &["init", "-q"]);
    git_at(&clone, &["add", "README.md"]);
    git_at(&clone, &["commit", "-q", "-m", "Initial commit"]);
    write(&u.cfg(), "repo = \"~/git/memories\"\n");
    let out = u.run(&["init", "--no-backfill"]);
    assert!(out.contains("using the existing git repository"), "{out}");
    assert!(git_at(&clone, &["log", "--format=%s", "-1"]).starts_with("import"));

    // A folder of other files is refused even when named.
    let v = NewUser::new(&[]);
    write(&v.home.join("Documents/tax.pdf"), "pdf\n");
    let out = v.output(&["init", "--no-backfill", "--repo", "~/Documents"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a git repository"));
    assert!(!v.home.join("Documents/.git").exists());
}

#[test]
fn init_records_through_a_symlinked_config_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    // The config lives in a dotfiles repository and is linked into place.
    let u = NewUser::new(&["code"]);
    let real = u.home.join("dotfiles/memsaga.toml");
    write(&real, "reporter = false\n");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir_all(u.cfg().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, u.cfg()).unwrap();

    u.run(&["init", "--no-backfill"]);
    assert!(fs::symlink_metadata(u.cfg())
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read_to_string(&real).unwrap(),
        "repo = \"~/code/memories\"\nreporter = false\n"
    );
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Another spelling of the recorded path is the same path, not a conflict.
    u.run(&["init", "--no-backfill", "--repo", "~/code/../code/memories"]);
}

// ---- grimmerk/memsaga#60: hold back a file whose new lines look like a secret

/// A string of a GitHub token's shape, built so that this file holds none.
fn fake_key() -> String {
    format!("{}{}{}", "gh", "p_", "Zq8xW2vR5tY7uI1oP3aS6dF9gH4jK0lMnB2c")
}

/// The key appears in no commit reachable from any ref.
fn assert_key_in_no_commit(fx: &Fx, key: &str) {
    let log = git(fx, &["log", "--all", "-p", "--format=%B"]);
    assert!(!log.contains(key), "the key reached history");
}

#[test]
fn a_file_with_a_new_secret_line_is_held_and_the_rest_commits() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("fact\ntoken {key}\n"));
    write(&fx.claude.join("CLAUDE.md"), "# global, edited\n");
    hook(&fx, &stop("s1"));
    assert_eq!(commits(&fx), 2, "CLAUDE.md still commits");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/CLAUDE.md"]),
        "# global, edited\n"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "fact\n"
    );
    assert_key_in_no_commit(&fx, &key);
    // memsaga's own copy is back at its committed version, not left modified.
    assert_eq!(
        fs::read_to_string(fx.repo.join("claude/memory/-h-git-a/one.md")).unwrap(),
        "fact\n"
    );
    assert!(git(&fx, &["status", "--porcelain"]).trim().is_empty());
    // The live file is never touched.
    assert!(fs::read_to_string(&mem).unwrap().contains(&key));
    // status names the file and line, the reporter says it once.
    let v = status_json(&fx);
    assert_eq!(v["held"][0]["path"], "claude/memory/-h-git-a/one.md", "{v}");
    assert_eq!(v["held"][0]["line"], 2);
    assert_eq!(v["held"][0]["rule"], "github-token");
    let r = run(&fx, &["report"]);
    assert!(r.contains("held back claude/memory/-h-git-a/one.md"), "{r}");
    assert!(!run(&fx, &["report"]).contains("held back"));
    // Another turn that changes something else: still held, no new notice.
    write(&fx.claude.join("CLAUDE.md"), "# global, edited twice\n");
    hook(&fx, &stop("s2"));
    assert_eq!(commits(&fx), 3);
    assert!(!run(&fx, &["report"]).contains("held back"));
    // The key never shows up in what memsaga prints or stores.
    let text = run(&fx, &["status"]);
    assert!(text.contains("held back") && !text.contains(&key), "{text}");
    for f in ["events.jsonl", "held.json"] {
        let p = fx.repo.join(".git/memsaga").join(f);
        assert!(!fs::read_to_string(&p).unwrap().contains(&key), "{f}");
    }
    let held_events = fs::read_to_string(fx.repo.join(".git/memsaga/events.jsonl"))
        .unwrap()
        .matches("\"kind\":\"held\"")
        .count();
    assert_eq!(held_events, 1, "one event while the set does not change");
    // Once the line is gone, the file commits and nothing is held; the
    // reporter says so once.
    write(&mem, "fact\nno token here\n");
    hook(&fx, &stop("s3"));
    let r = run(&fx, &["report"]);
    assert!(
        r.contains("no longer held back: claude/memory/-h-git-a/one.md"),
        "{r}"
    );
    assert!(!run(&fx, &["report"]).contains("no longer held"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "fact\nno token here\n"
    );
    assert!(status_json(&fx)["held"].as_array().unwrap().is_empty());
}

#[test]
fn a_held_settings_key_removed_live_is_not_written_back_by_two_way_sync() {
    let fx = fixture("turn", "files = [\"CLAUDE.md\", \"settings.json\"]\n");
    let settings = fx.claude.join("settings.json");
    write(&settings, "{\"a\":1}\n");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    write(
        &settings,
        &format!("{{\"a\":1,\"env\":{{\"T\":\"{key}\"}}}}\n"),
    );
    hook(&fx, &stop("s1"));
    assert_eq!(status_json(&fx)["held"][0]["path"], "claude/settings.json");
    // The user takes the key out again; later hooks and a sync run.
    write(&settings, "{\"a\":2}\n");
    hook(&fx, &pre_tool("Edit", &settings, "s2"));
    hook(&fx, &stop("s2"));
    run(&fx, &["sync"]);
    let live = fs::read_to_string(&settings).unwrap();
    assert!(!live.contains(&key), "the key came back: {live}");
    assert!(live.contains("\"a\":2"), "{live}");
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
    assert!(status_json(&fx)["held"].as_array().unwrap().is_empty());
    assert_key_in_no_commit(&fx, &key);
}

#[test]
fn a_new_file_with_a_secret_is_held_and_its_live_file_survives_sync() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let two = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&two, &format!("{key}\n"));
    hook(&fx, &stop("s1"));
    assert!(!head_files(&fx).iter().any(|f| f.ends_with("/two.md")));
    assert!(!fx.repo.join("claude/memory/-h-git-a/two.md").exists());
    hook(&fx, &pre_tool("Edit", &two, "s2"));
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(&two).unwrap(), format!("{key}\n"));
    assert_key_in_no_commit(&fx, &key);
    write(&two, "clean\n");
    hook(&fx, &stop("s3"));
    assert!(head_files(&fx).iter().any(|f| f.ends_with("/two.md")));
}

#[test]
fn a_users_own_file_in_the_repository_is_held_but_never_touched() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let note = fx.repo.join("manual/note.md");
    let body = format!("mine\n{key}\n");
    write(&note, &body);
    write(&fx.claude.join("CLAUDE.md"), "# global, edited\n");
    hook(&fx, &stop("s1"));
    assert!(!head_files(&fx).iter().any(|f| f == "manual/note.md"));
    assert_eq!(fs::read_to_string(&note).unwrap(), body);
    assert_key_in_no_commit(&fx, &key);
    // A hand edit of a mirrored file that differs from the live file: unstaged
    // only, the edit stays.
    let hand = fx.repo.join("claude/CLAUDE.md");
    let edited = format!("# hand edit\n{key}\n");
    write(&hand, &edited);
    hook(&fx, &stop("s2"));
    assert_eq!(fs::read_to_string(&hand).unwrap(), edited);
    assert_key_in_no_commit(&fx, &key);
}

#[test]
fn the_allow_marker_a_fingerprint_or_the_switch_let_a_match_commit() {
    let key = fake_key();
    // The marker on the line.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("{key} memsaga:allow-secret\n"));
    hook(&fx, &stop("s1"));
    assert!(git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]).contains(&key));
    // The fingerprint the notice printed, in allow_secrets.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("{key}\n"));
    hook(&fx, &stop("s1"));
    let fp = status_json(&fx)["held"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    let cfg = fs::read_to_string(&fx.cfg).unwrap();
    fs::write(&fx.cfg, format!("allow_secrets = [\"{fp}\"]\n{cfg}")).unwrap();
    hook(&fx, &stop("s2"));
    assert!(git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]).contains(&key));
    // The switch.
    let fx = fixture("turn", "scan_secrets = false\n");
    run(&fx, &["init", "--no-backfill"]);
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("{key}\n"));
    hook(&fx, &stop("s1"));
    assert!(git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]).contains(&key));
}

#[test]
fn a_renamed_file_with_an_old_committed_key_is_not_held() {
    let key = fake_key();
    let fx = fixture("turn", "scan_secrets = false\n");
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("fact\n{key}\n"));
    run(&fx, &["init", "--no-backfill"]);
    let cfg = fs::read_to_string(&fx.cfg).unwrap();
    fs::write(
        &fx.cfg,
        cfg.replace("scan_secrets = false", "scan_secrets = true"),
    )
    .unwrap();
    fs::rename(&mem, fx.claude.join("projects/-h-git-a/memory/three.md")).unwrap();
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(files.iter().any(|f| f == "claude/memory/-h-git-a/three.md"));
    assert!(!files.iter().any(|f| f == "claude/memory/-h-git-a/one.md"));
    assert!(status_json(&fx)["held"].as_array().unwrap().is_empty());
}

#[test]
fn diff_leaves_a_held_file_out_of_the_patch() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    write(
        &fx.claude.join("projects/-h-git-a/memory/one.md"),
        &format!("fact\n{key}\n"),
    );
    let out = run(&fx, &["diff"]);
    assert!(
        out.contains("held back claude/memory/-h-git-a/one.md"),
        "{out}"
    );
    assert!(!out.contains(&key), "{out}");
}

#[test]
fn backfill_leaves_out_a_version_with_a_key_that_was_later_removed() {
    let fx = fixture("turn", "");
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    let key = fake_key();
    let transcript = format!(
        concat!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{p}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-02T11:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{p}\",\"content\":\"v2 {k}\\n\"}}}}]}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-03T12:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{p}\",\"content\":\"v3 fact\\n\"}}}}]}}}}\n",
        ),
        p = mem.display(),
        k = key
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = run(&fx, &["init"]);
    assert!(out.contains("1 old version left out"), "{out}");
    assert_key_in_no_commit(&fx, &key);
    let all = git(&fx, &["log", "--all", "-p"]);
    assert!(all.contains("v1 fact") && all.contains("v3 fact"), "{all}");
}

#[test]
fn a_held_file_does_not_block_merging_an_origin_change_to_it() {
    let fx = fixture("turn", "");
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, "a\nb\nc\nd\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("A\nb\nc\nd\n"),
    );
    let key = fake_key();
    write(&mem, &format!("a\nb\nc\nd\n{key}\n"));
    hook(&fx, &stop("s1"));
    run(&fx, &["sync"]);
    let live = fs::read_to_string(&mem).unwrap();
    assert_eq!(live, format!("A\nb\nc\nd\n{key}\n"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "A\nb\nc\nd\n"
    );
    assert_eq!(
        status_json(&fx)["held"][0]["path"],
        "claude/memory/-h-git-a/one.md"
    );
    assert_key_in_no_commit(&fx, &key);
    git_at(&other, &["pull", "-q"]);
    assert!(!git_at(&other, &["log", "--all", "-p"]).contains(&key));
}

#[test]
fn a_session_title_with_a_key_shape_is_left_out_of_the_commit() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let transcript = fx.repo.parent().unwrap().join("t.jsonl");
    write(
        &transcript,
        &format!("{{\"type\":\"custom-title\",\"customTitle\":\"use {key}\"}}\n"),
    );
    write(&fx.claude.join("CLAUDE.md"), "# changed\n");
    hook(
        &fx,
        &format!(
            "{{\"hook_event_name\":\"Stop\",\"session_id\":\"s1\",\"cwd\":\"/h/git/a\",\"transcript_path\":\"{}\"}}",
            transcript.display()
        ),
    );
    let msg = git(&fx, &["log", "-1", "--format=%B"]);
    assert!(msg.starts_with("Stop: claude:CLAUDE.md\n"), "{msg}");
    assert_key_in_no_commit(&fx, &key);
}

#[test]
fn the_first_import_holds_a_live_file_that_already_has_a_key() {
    let fx = fixture("turn", "");
    let key = fake_key();
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("fact\n{key}\n"));
    let out = run(&fx, &["init", "--no-backfill"]);
    assert!(
        out.contains("held back claude/memory/-h-git-a/one.md"),
        "{out}"
    );
    assert!(!out.contains(&key), "{out}");
    let files = head_files(&fx);
    assert!(files.iter().any(|f| f == "claude/CLAUDE.md"));
    assert!(!files.iter().any(|f| f == "claude/memory/-h-git-a/one.md"));
    assert!(!fx.repo.join("claude/memory/-h-git-a/one.md").exists());
    assert_key_in_no_commit(&fx, &key);
    assert!(fs::read_to_string(&mem).unwrap().contains(&key));
}

#[test]
fn a_text_file_marked_minus_diff_is_still_checked() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let ga = fx.repo.join(".gitattributes");
    let mut text = fs::read_to_string(&ga).unwrap_or_default();
    text.push_str("*.md -diff\n");
    write(&ga, &text);
    let key = fake_key();
    write(
        &fx.claude.join("projects/-h-git-a/memory/one.md"),
        &format!("fact\n{key}\n"),
    );
    hook(&fx, &stop("s1"));
    assert_eq!(
        status_json(&fx)["held"][0]["path"],
        "claude/memory/-h-git-a/one.md"
    );
    assert_key_in_no_commit(&fx, &key);
}

#[test]
fn an_explicit_backfill_never_touches_the_users_uncommitted_file() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let note = fx.repo.join("manual/note.md");
    let body = format!("mine\n{key}\n");
    write(&note, &body);
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        mem.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    run(&fx, &["backfill"]);
    assert_eq!(fs::read_to_string(&note).unwrap(), body);
    assert_key_in_no_commit(&fx, &key);
}

/// A file name that is not UTF-8 is mangled in the diff text, so the
/// unstage may miss it; the commit must then stop rather than take the key.
/// Linux only: macOS file systems refuse such names.
#[cfg(target_os = "linux")]
#[test]
fn a_held_file_whose_name_is_not_utf8_is_never_committed() {
    use std::os::unix::ffi::OsStrExt;
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let name = std::ffi::OsStr::from_bytes(b"note-\xff.md");
    let p = fx.repo.join("manual").join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, format!("{key}\n")).unwrap();
    write(&fx.claude.join("CLAUDE.md"), "# global, edited\n");
    hook(&fx, &stop("s1"));
    assert_key_in_no_commit(&fx, &key);
    // Failed closed: nothing committed, and the user is told so.
    assert_eq!(commits(&fx), 1);
    let v = status_json(&fx);
    assert!(
        v["held_error"]
            .as_str()
            .unwrap_or("")
            .contains("still staged"),
        "{v}"
    );
    let r = run(&fx, &["report"]);
    assert!(r.contains("nothing was committed"), "{r}");
    assert!(!r.contains(&key));
    assert!(!run(&fx, &["report"]).contains("nothing was committed"));
}

/// The user's git config cannot change what the check reads: merged hunks
/// with unchanged lines between them (`diff.interHunkContext`), other path
/// prefixes (`diff.mnemonicPrefix`), and a name with a space (git ends it
/// with a tab in the diff header).
#[test]
fn the_check_holds_whatever_the_users_git_diff_config_says() {
    let fx = fixture("turn", "");
    let mem = fx.claude.join("projects/-h-git-a/memory/my notes.md");
    write(&mem, "one\ntwo\nthree\nfour\n");
    run(&fx, &["init", "--no-backfill"]);
    git(&fx, &["config", "diff.interHunkContext", "10"]);
    git(&fx, &["config", "diff.mnemonicPrefix", "true"]);
    let key = fake_key();
    write(&mem, &format!("ONE\ntwo\nthree\nfour {key}\n"));
    write(&fx.claude.join("CLAUDE.md"), "# global, edited\n");
    hook(&fx, &stop("s1"));
    let v = status_json(&fx);
    assert_eq!(
        v["held"][0]["path"], "claude/memory/-h-git-a/my notes.md",
        "{v}"
    );
    assert_eq!(v["held"][0]["line"], 4);
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/CLAUDE.md"]),
        "# global, edited\n",
        "the other file still commits"
    );
    assert_key_in_no_commit(&fx, &key);
}

/// A private key rotated in place: only its base64 lines change, so its
/// BEGIN line is not in the diff at all.
#[test]
fn a_private_key_rotated_in_place_is_held() {
    let head = format!("{}{}", "-----BEGIN RSA ", "PRIVATE KEY-----");
    let end = format!("{}{}", "-----END RSA ", "PRIVATE KEY-----");
    let old = "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gunVTLw";
    let new = "MIIEpAIBAAKCAQEA7bq98fdV3Kq3Y9mR0nQ2sX1zW4vB8cH6jL0pT5uE2iO9aD3fG7kM";
    let fx = fixture("turn", "scan_secrets = false\n");
    let mem = fx.claude.join("projects/-h-git-a/memory/one.md");
    write(&mem, &format!("fact\n{head}\n{old}\n{end}\n"));
    run(&fx, &["init", "--no-backfill"]);
    let cfg = fs::read_to_string(&fx.cfg).unwrap();
    fs::write(
        &fx.cfg,
        cfg.replace("scan_secrets = false", "scan_secrets = true"),
    )
    .unwrap();
    write(&mem, &format!("fact\n{head}\n{new}\n{end}\n"));
    hook(&fx, &stop("s1"));
    let v = status_json(&fx);
    assert_eq!(v["held"][0]["path"], "claude/memory/-h-git-a/one.md", "{v}");
    assert_eq!(v["held"][0]["line"], 3);
    assert!(!git(&fx, &["log", "--all", "-p"]).contains(new));
}

/// A file name holding a newline: held under its real name, announced once,
/// and released once.
#[test]
fn a_held_file_named_with_a_newline_is_reported_once() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let key = fake_key();
    let mem = fx.claude.join("projects/-h-git-a/memory/a\nb.md");
    write(&mem, &format!("{key}\n"));
    hook(&fx, &stop("s1"));
    assert_eq!(
        status_json(&fx)["held"][0]["path"],
        "claude/memory/-h-git-a/a\nb.md"
    );
    assert!(run(&fx, &["report"]).contains("held back"));
    assert!(!run(&fx, &["report"]).contains("held back"));
    write(&mem, "clean\n");
    hook(&fx, &stop("s2"));
    let out = run(&fx, &["report"]);
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect(&out);
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(
        msg.ends_with("no longer held back: claude/memory/-h-git-a/a\nb.md"),
        "{msg:?}"
    );
    assert!(!run(&fx, &["report"]).contains("held back"));
    assert_key_in_no_commit(&fx, &key);
}

// ---- Changes of HEAD memsaga did not record (the 2026-11-24 incident) ----

/// The data repository's branch.
fn branch(fx: &Fx) -> String {
    git(fx, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string()
}

/// A live change that makes the next Stop sweep and commit something.
fn touch_memory(fx: &Fx, text: &str, session: &str) {
    let memory = fx.claude.join("projects/-h-git-a/memory/MEMORY.md");
    write(&memory, text);
    hook(fx, &post_tool_use(&memory, session));
    hook(fx, &stop(session));
}

fn live_one(fx: &Fx) -> PathBuf {
    fx.claude.join("projects/-h-git-a/memory/one.md")
}

#[test]
fn a_merge_without_its_record_never_lets_stale_live_files_overwrite_it() {
    // 2026-11-24: memsaga merged origin and was stopped before it recorded
    // what the merge changed; the next sweep took the merged files for its
    // own commits and copied the machine's stale live files over them.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    write(
        &other.join("claude/memory/-h-git-a/one.md"),
        "newer elsewhere\n",
    );
    write(
        &other.join("claude/memory/-h-git-a/added.md"),
        "added elsewhere\n",
    );
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-q", "-m", "elsewhere"]);
    git_at(&other, &["push", "-q"]);
    // What a merge stopped before its record leaves: HEAD moved, no list.
    let b = branch(&fx);
    git(&fx, &["fetch", "-q", "origin"]);
    git(&fx, &["merge", "-q", "--no-edit", &format!("origin/{b}")]);
    assert_eq!(status_json(&fx)["unrecorded_head"], true);
    touch_memory(&fx, "- idx\n- local\n", "s1");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "newer elsewhere\n",
        "the sweep reverted a newer file"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/MEMORY.md"]),
        "- idx\n- local\n",
        "the live change was committed"
    );
    let v = status_json(&fx);
    assert!(
        v["incoming"]["claude/memory/-h-git-a/one.md"].is_object(),
        "{v}"
    );
    assert!(
        v["incoming"]["claude/memory/-h-git-a/added.md"].is_object(),
        "{v}"
    );
    assert_eq!(v["unrecorded_head"], false, "{v}");
    // sync brings both to the live side.
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(live_one(&fx)).unwrap(),
        "newer elsewhere\n"
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("projects/-h-git-a/memory/added.md")).unwrap(),
        "added elsewhere\n"
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

#[test]
fn the_first_run_after_an_upgrade_starts_from_the_last_commit_memsaga_made() {
    // A machine upgraded from a version without the record, after a merge
    // that version never recorded (as on 2026-11-24): the record starts at
    // memsaga's last commit, not at HEAD, so the merge is still taken.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("newer elsewhere\n"),
    );
    git(&fx, &["update-ref", "-d", "refs/memsaga/recorded"]);
    let b = branch(&fx);
    git(&fx, &["fetch", "-q", "origin"]);
    git(&fx, &["merge", "-q", "--no-edit", &format!("origin/{b}")]);
    touch_memory(&fx, "- idx\n- local\n", "s1");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "newer elsewhere\n"
    );
    assert!(status_json(&fx)["incoming"]["claude/memory/-h-git-a/one.md"].is_object());
}

#[test]
fn a_pull_by_hand_in_the_data_repository_reaches_the_live_files_at_the_next_prompt() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# from elsewhere\n"));
    let b = branch(&fx);
    git(&fx, &["pull", "-q", "--no-rebase", "origin", &b]);
    let out = hook(
        &fx,
        &hook_json("UserPromptSubmit", "s1", ",\"prompt\":\"go on\""),
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# from elsewhere\n"
    );
    // CLAUDE.md is loaded at session start: the model is told.
    assert!(out.contains("CLAUDE.md"), "{out}");
    assert_eq!(status_json(&fx)["unrecorded_head"], false);
}

#[test]
fn a_write_after_a_pull_by_hand_is_refused_until_the_file_is_read_again() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("from elsewhere\n"),
    );
    let b = branch(&fx);
    git(&fx, &["pull", "-q", "--no-rebase", "origin", &b]);
    // Origin itself no longer looks moved: the pull updated its tracking ref.
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let one = live_one(&fx);
    let reason = denied(&hook(&fx, &pre_tool("Write", &one, "s1"))).expect("refused");
    assert!(reason.contains("Read it again"), "{reason}");
    assert_eq!(fs::read_to_string(&one).unwrap(), "from elsewhere\n");
}

#[test]
fn a_commit_by_hand_in_the_data_repository_reaches_the_live_file() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let repo_one = fx.repo.join("claude/memory/-h-git-a/one.md");
    fs::write(&repo_one, "edited and committed in the clone\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "by hand"]);
    touch_memory(&fx, "- idx\n- local\n", "s1");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "edited and committed in the clone\n",
        "the live file was copied over a commit made by hand"
    );
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(live_one(&fx)).unwrap(),
        "edited and committed in the clone\n"
    );
}

#[test]
fn a_reset_by_hand_lets_the_live_files_win_and_a_rebase_keeps_the_other_side() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    let one = live_one(&fx);
    // A reset: the commits it drops brought nothing from elsewhere, so
    // nothing is taken from it and the live files win.
    write(&one, "kept live\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    git(&fx, &["reset", "-q", "--hard", "HEAD~1"]);
    touch_memory(&fx, "- idx\n- after reset\n", "s2");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "kept live\n"
    );
    assert_eq!(fs::read_to_string(&one).unwrap(), "kept live\n");
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
    // A pull --rebase: HEAD no longer contains the recorded commit, but
    // what origin changed is still taken, and reaches the live file.
    push_from_other(&other, "claude/CLAUDE.md", Some("# from elsewhere\n"));
    let b = branch(&fx);
    git_at(&fx.repo, &["pull", "-q", "--rebase", "origin", &b]);
    touch_memory(&fx, "- idx\n- after rebase\n", "s3");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/CLAUDE.md"]),
        "# from elsewhere\n"
    );
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# from elsewhere\n"
    );
    assert_eq!(fs::read_to_string(&one).unwrap(), "kept live\n");
}

#[test]
fn a_sweep_stopped_between_its_commit_and_its_record_is_not_taken_for_a_change_from_elsewhere() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    // An edit and a new file in the same sweep.
    let added = fx.claude.join("projects/-h-git-a/memory/added.md");
    write(&one, "committed by a sweep\n");
    write(&added, "added by the same sweep\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    // As a sweep stopped right after `git commit` leaves it: the record
    // still at the previous commit, the copies still on the uncommitted list.
    let blob = |rel: &str| {
        git(&fx, &["rev-parse", &format!("HEAD:{rel}")])
            .trim()
            .to_string()
    };
    write(
        &fx.repo.join(".git/memsaga/preview.json"),
        &format!(
            "{{\"claude/memory/-h-git-a/one.md\":\"{}\",\"claude/memory/-h-git-a/added.md\":\"{}\"}}",
            blob("claude/memory/-h-git-a/one.md"),
            blob("claude/memory/-h-git-a/added.md")
        ),
    );
    git(&fx, &["update-ref", "refs/memsaga/recorded", "HEAD~1"]);
    // The live files move on before the next sweep.
    write(&one, "edited again\n");
    write(&added, "added, then edited\n");
    hook(&fx, &post_tool_use(&one, "s2"));
    hook(&fx, &stop("s2"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "edited again\n"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/added.md"]),
        "added, then edited\n"
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

#[test]
fn nothing_is_swept_while_the_data_repository_is_in_the_middle_of_a_merge() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("theirs\n"));
    let repo_one = fx.repo.join("claude/memory/-h-git-a/one.md");
    fs::write(&repo_one, "ours\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "ours by hand"]);
    git(&fx, &["fetch", "-q", "origin"]);
    let b = branch(&fx);
    let merge = |msg: &str| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&fx.repo)
            .args(["-c", "user.name=o", "-c", "user.email=o@o"])
            .args(["merge", "-q", "-m", msg, &format!("origin/{b}")])
            .output()
            .unwrap();
        assert!(!out.status.success(), "the merge was meant to conflict");
    };
    // A merge by hand, stopped on a conflict.
    merge("merge by hand");
    let before = commits(&fx);
    touch_memory(&fx, "- idx\n- during the merge\n", "s1");
    assert_eq!(
        commits(&fx),
        before,
        "a sweep committed in the middle of a merge"
    );
    let log = fs::read_to_string(fx.repo.join(".git/memsaga/memsaga.log")).unwrap();
    assert!(log.contains("in the middle of a merge"), "{log}");
    let out = cmd(&fx).arg("sweep").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(live_one(&fx)).unwrap(), "fact\n");
    let v = status_json(&fx);
    assert!(
        v["repo_blocked"]
            .as_str()
            .is_some_and(|r| r.contains("middle of a merge")),
        "{v}"
    );
    // Never aborted for the user, not even with memsaga's own message (what
    // a merge memsaga was stopped in looks like): nothing proves who started
    // it. Once it is aborted by hand, work goes on.
    git(&fx, &["merge", "--abort"]);
    merge(&format!("sync: merge origin/{b}"));
    let out = cmd(&fx).arg("sweep").output().unwrap();
    assert!(!out.status.success());
    assert!(fx.repo.join(".git/MERGE_HEAD").exists());
    git(&fx, &["merge", "--abort"]);
    run(&fx, &["sweep"]);
    assert!(commits(&fx) > before);
    // A sequence of cherry-picks or reverts left half-way stops it too.
    fs::create_dir_all(fx.repo.join(".git/sequencer")).unwrap();
    let out = cmd(&fx).arg("sweep").output().unwrap();
    assert!(!out.status.success());
    fs::remove_dir_all(fx.repo.join(".git/sequencer")).unwrap();
    run(&fx, &["sweep"]);
}

#[test]
fn an_unreadable_incoming_list_stops_sweeps_instead_of_reading_as_empty() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let repo_one = fx.repo.join("claude/memory/-h-git-a/one.md");
    // A hand edit in the clone waits on the list...
    fs::write(&repo_one, "edited in the clone\n").unwrap();
    run(&fx, &["sweep"]);
    assert!(status_json(&fx)["incoming"]["claude/memory/-h-git-a/one.md"].is_object());
    // ...and the list is cut short, as a write stopped half-way left it.
    fs::write(
        fx.repo.join(".git/memsaga/incoming.json"),
        "{\n  \"claude/memory",
    )
    .unwrap();
    let out = cmd(&fx).arg("sweep").output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("incoming.json"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(&repo_one).unwrap(),
        "edited in the clone\n"
    );
    let v = status_json(&fx);
    assert!(
        v["incoming_error"]
            .as_str()
            .is_some_and(|e| e.contains("incoming.json")),
        "{v}"
    );
}

#[test]
fn nothing_is_swept_or_synced_while_a_conflict_is_unresolved() {
    // A `git stash pop` by hand that conflicts leaves conflict markers and no
    // MERGE_HEAD: a sweep would commit the markers, and sync would write them
    // to the live file.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let repo_one = fx.repo.join("claude/memory/-h-git-a/one.md");
    fs::write(&repo_one, "stashed\n").unwrap();
    git_at(&fx.repo, &["stash", "-q"]);
    // memsaga commits a live edit of the same line: HEAD stays recorded, so
    // each command's own check is what stops it (no reconcile runs first).
    let one = live_one(&fx);
    write(&one, "committed\n");
    hook(&fx, &post_tool_use(&one, "s0"));
    hook(&fx, &stop("s0"));
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&fx.repo)
        .args(["stash", "pop", "-q"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "the pop was meant to conflict");
    let before = commits(&fx);
    touch_memory(&fx, "- idx\n- during the conflict\n", "s1");
    assert_eq!(commits(&fx), before, "a sweep committed conflict markers");
    let out = cmd(&fx).arg("sync").output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unresolved conflicts"),
        "{out:?}"
    );
    // A preview writes the working tree too.
    let out = cmd(&fx).arg("diff").output().unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unresolved conflicts"),
        "{out:?}"
    );
    // `pull` reaches settle without a sweep first.
    let out = cmd(&fx).arg("pull").output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unresolved conflicts"),
        "{out:?}"
    );
    assert_eq!(fs::read_to_string(live_one(&fx)).unwrap(), "committed\n");
    assert!(status_json(&fx)["repo_blocked"]
        .as_str()
        .is_some_and(|r| r.contains("unresolved conflicts")));
    // A backfill would write over the conflicted file before staging it.
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        live_one(&fx).display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = cmd(&fx).arg("backfill").output().unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unresolved conflicts"),
        "{out:?}"
    );
}

#[test]
fn an_explicit_backfill_never_brings_old_versions_to_the_live_files() {
    // A backfill commits old versions on top of HEAD; they are memsaga's own
    // commits, not changes from elsewhere, so the live files keep their text.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    write(&one, "current\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    run(&fx, &["backfill"]);
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(&one).unwrap(), "current\n");
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "current\n"
    );
}

#[test]
fn deleting_a_second_copy_of_a_live_file_never_deletes_the_live_file() {
    // A copy under an older layout, committed and later deleted by hand
    // while the file's own path stays: the deletion removed a duplicate.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let legacy = "claude/projects/-h-git-a/memory/one.md";
    write(&fx.repo.join(legacy), "fact\n");
    git_at(&fx.repo, &["add", "--", legacy]);
    git_at(&fx.repo, &["commit", "-q", "-m", "a second copy"]);
    run(&fx, &["pull"]);
    git_at(&fx.repo, &["rm", "-q", "--", legacy]);
    git_at(&fx.repo, &["commit", "-q", "-m", "the second copy removed"]);
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(live_one(&fx)).unwrap(), "fact\n");
    assert!(head_files(&fx)
        .iter()
        .any(|f| f == "claude/memory/-h-git-a/one.md"));
}

#[test]
fn a_session_start_after_a_pull_by_hand_brings_claude_md_in() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# from elsewhere\n"));
    let b = branch(&fx);
    git(&fx, &["pull", "-q", "--no-rebase", "origin", &b]);
    // Origin's answer is fresh and says "not moved"; only the record knows.
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let out = hook(
        &fx,
        &hook_json("SessionStart", "s1", ",\"source\":\"startup\""),
    );
    assert_eq!(
        fs::read_to_string(fx.claude.join("CLAUDE.md")).unwrap(),
        "# from elsewhere\n"
    );
    assert!(out.contains("CLAUDE.md"), "{out}");
}

#[test]
fn a_merge_on_push_is_recorded_so_a_later_live_edit_is_committed() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/memory/-h-git-a/one.md", Some("same edit\n"));
    // The same edit made here and not swept yet: the push is rejected,
    // origin is merged, and the file is already in step.
    let one = live_one(&fx);
    write(&one, "same edit\n");
    run(&fx, &["push"]);
    // An edit made afterwards is this machine's own: the next Stop commits it.
    write(&one, "edited after the merge\n");
    hook(&fx, &post_tool_use(&one, "s1"));
    hook(&fx, &stop("s1"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/memory/-h-git-a/one.md"]),
        "edited after the merge\n"
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

/// Each machine decides on its own whether it can store memory under
/// home-relative names (`HOME-…`): a directory elsewhere whose name starts
/// like its home makes it keep live names, and that can change on a machine
/// when such a directory appears. Machines that decide differently must
/// still keep each other's memory where Claude reads it: the other machine's
/// rename of the directory is not a deletion of this machine's live file.
#[test]
fn a_machine_that_stops_using_home_relative_names_keeps_the_others_memory() {
    let tmp = TempDir::new().unwrap();
    let a = Machine::new(tmp.path(), "alpha");
    let b = Machine::new(tmp.path(), "beta");
    let on_a = a.memory_dir("git/webapp").join("fact.md");
    write(&on_a, "from alpha\n");
    a.run(&["init", "--no-backfill"]);
    let origin = tmp.path().join("origin.git");
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&origin)
        .status()
        .unwrap()
        .success());
    plain_git(
        &a.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    a.run(&["push"]);
    assert!(std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&b.repo)
        .status()
        .unwrap()
        .success());
    b.run(&["restore", "--all", "--yes"]);
    let on_b = b.memory_dir("git/webapp").join("fact.md");
    assert_eq!(fs::read_to_string(&on_b).unwrap(), "from alpha\n");
    b.run(&["sync"]);
    // Later a directory appears whose name starts like beta's home: from
    // now on beta keeps live names.
    fs::create_dir_all(tmp.path().join("beta-old")).unwrap();
    for _ in 0..2 {
        b.run(&["sync"]);
        a.run(&["sync"]);
    }
    let files = plain_git(&a.repo, &["ls-files", "claude/memory"]);
    assert_eq!(
        fs::read_to_string(&on_a).ok().as_deref(),
        Some("from alpha\n"),
        "alpha lost its memory; repository: {files}"
    );
    assert_eq!(
        fs::read_to_string(&on_b).ok().as_deref(),
        Some("from alpha\n")
    );
    // Not checked here: the two machines still rename the directory back and
    // forth on every sync (a commit each time), grimmerk/memsaga#65.
}

#[test]
fn a_move_within_the_repository_that_git_cannot_see_as_a_rename_keeps_the_live_file() {
    // Moved to the older layout and rewritten in the same commit: git lists
    // a deletion and an addition, and both paths stand for one live file.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    fs::create_dir_all(fx.repo.join("claude/projects/-h-git-a/memory")).unwrap();
    git_at(
        &fx.repo,
        &[
            "mv",
            "claude/memory/-h-git-a/one.md",
            "claude/projects/-h-git-a/memory/one.md",
        ],
    );
    fs::write(
        fx.repo.join("claude/projects/-h-git-a/memory/one.md"),
        "an entirely different text\nwith nothing in common\n",
    )
    .unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "moved and rewritten"]);
    // The move is an edit of the one live file: written, not a conflict,
    // and never deleted on the way.
    let out = run(&fx, &["pull"]);
    assert!(!out.contains("conflict"), "{out}");
    assert_eq!(
        fs::read_to_string(live_one(&fx)).ok().as_deref(),
        Some("an entirely different text\nwith nothing in common\n"),
        "{out}"
    );
    assert!(!out.contains("deleted"), "{out}");
}

#[test]
fn a_read_after_a_deletion_committed_by_hand_brings_the_deletion_in_first() {
    let fx = fixture("turn", "");
    let two = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&two, "two\n");
    run(&fx, &["init", "--no-backfill"]);
    git_at(&fx.repo, &["rm", "-q", "claude/memory/-h-git-a/two.md"]);
    git_at(&fx.repo, &["commit", "-q", "-m", "deleted by hand"]);
    // The repository file is gone, so there is no newer mtime to notice.
    hook(&fx, &pre_tool("Read", &two, "s1"));
    assert!(
        !two.exists(),
        "the deletion did not reach the live side before the Read"
    );
}

#[test]
fn a_hand_edit_of_a_file_git_is_told_not_to_stat_is_still_kept() {
    // `assume-unchanged` hides the edit from `git diff-files`; the guard
    // must look at the content.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rel = "claude/memory/-h-git-a/one.md";
    git(&fx, &["update-index", "--assume-unchanged", rel]);
    fs::write(fx.repo.join(rel), "edited in the clone\n").unwrap();
    run(&fx, &["sweep"]);
    assert_eq!(
        fs::read_to_string(fx.repo.join(rel)).unwrap(),
        "edited in the clone\n"
    );
    assert!(status_json(&fx)["incoming"][rel].is_object());
}

#[test]
fn an_unreadable_incoming_list_stops_a_merge_before_it_changes_the_repository() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# from elsewhere\n"));
    write(&fx.repo.join(".git/memsaga/incoming.json"), "{\n  \"claude");
    let head = git(&fx, &["rev-parse", "HEAD"]);
    let out = cmd(&fx).arg("pull").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(
        git(&fx, &["rev-parse", "HEAD"]),
        head,
        "merged with an unreadable list"
    );
}

#[test]
fn the_first_run_after_an_upgrade_looks_past_commits_a_reset_dropped() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    touch_memory(&fx, "- idx\n- dropped later\n", "s1");
    // Back to the import, then a commit by hand, all before the upgrade.
    git(&fx, &["reset", "-q", "--hard", "HEAD~1"]);
    let rel = "claude/memory/-h-git-a/one.md";
    fs::write(fx.repo.join(rel), "committed by hand after the reset\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "by hand"]);
    git(&fx, &["update-ref", "-d", "refs/memsaga/recorded"]);
    touch_memory(&fx, "- idx\n- after\n", "s2");
    assert_eq!(
        git(&fx, &["show", &format!("HEAD:{rel}")]),
        "committed by hand after the reset\n"
    );
}

#[test]
fn a_deleted_file_is_named_as_deleted_even_in_a_large_pull() {
    let fx = fixture("turn", "");
    let two = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&two, "two\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    hook(&fx, &pre_read(&two, "s1"));
    // More files than a notice quotes, sorted before the deleted one.
    for i in 0..60 {
        write(
            &other.join(format!("claude/memory/-h-git-a/a{i:02}.md")),
            "new\n",
        );
    }
    fs::remove_file(other.join("claude/memory/-h-git-a/two.md")).unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-q", "-m", "many"]);
    git_at(&other, &["push", "-q"]);
    run(&fx, &["pull", "--check", "--max-age", "0"]);
    let out = hook(
        &fx,
        &hook_json("UserPromptSubmit", "s1", ",\"prompt\":\"go on\""),
    );
    assert!(!two.exists());
    assert!(out.contains("It was deleted"), "{out}");
}

#[test]
fn pull_check_for_one_file_counts_a_pull_by_hand_as_affecting_it() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(
        &other,
        "claude/memory/-h-git-a/one.md",
        Some("from elsewhere\n"),
    );
    let b = branch(&fx);
    git(&fx, &["pull", "-q", "--no-rebase", "origin", &b]);
    // Origin looks unmoved (the pull updated its tracking ref); the file is
    // still affected, through the change of HEAD memsaga did not record.
    let one = live_one(&fx);
    let v: serde_json::Value = serde_json::from_str(&run(
        &fx,
        &[
            "pull",
            "--check",
            "--max-age",
            "0",
            "--path",
            one.to_str().unwrap(),
        ],
    ))
    .unwrap();
    assert_eq!(v["moved"], false, "{v}");
    assert_eq!(v["affected"], true, "{v}");
}

#[test]
fn an_edit_from_elsewhere_reaches_a_file_missing_here() {
    let fx = fixture("turn", "");
    let two = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&two, "two\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // A file from elsewhere that this machine declined: in the repository
    // only, never had here.
    push_from_other(&other, "claude/hooks/elsewhere.sh", Some("v1\n"));
    run(
        &fx,
        &["sync", "--take", "live", "claude/hooks/elsewhere.sh"],
    );
    let elsewhere = fx.claude.join("hooks/elsewhere.sh");
    assert!(!elsewhere.exists());
    // A file this machine had, deleted here and not swept yet: the edit
    // elsewhere wins over the deletion (which stays in history).
    fs::remove_file(&two).unwrap();
    // Both change elsewhere.
    git_at(&other, &["pull", "-q"]);
    write(&other.join("claude/hooks/elsewhere.sh"), "v2\n");
    write(
        &other.join("claude/memory/-h-git-a/two.md"),
        "two, edited\n",
    );
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-q", "-m", "edited elsewhere"]);
    git_at(&other, &["push", "-q"]);
    // `pull` merges without sweeping first, as the hooks do.
    let out = run(&fx, &["pull"]);
    assert_eq!(
        fs::read_to_string(&elsewhere).ok().as_deref(),
        Some("v2\n"),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(&two).ok().as_deref(),
        Some("two, edited\n"),
        "{out}"
    );
    assert!(!out.contains("conflict"), "{out}");
}

#[test]
fn a_deletion_from_origin_reached_through_a_pull_rebase_is_taken() {
    let fx = fixture("turn", "");
    let two = fx.claude.join("projects/-h-git-a/memory/two.md");
    write(&two, "two\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // A local commit not pushed yet; origin deletes a file meanwhile.
    touch_memory(&fx, "- idx\n- local\n", "s1");
    push_from_other(&other, "claude/memory/-h-git-a/two.md", None);
    let b = branch(&fx);
    git_at(&fx.repo, &["pull", "-q", "--rebase", "origin", &b]);
    run(&fx, &["sync"]);
    assert!(
        !two.exists(),
        "origin's deletion did not reach the live side"
    );
    git_at(&other, &["pull", "-q"]);
    assert!(
        !other.join("claude/memory/-h-git-a/two.md").exists(),
        "the next push undid origin's deletion"
    );
    assert_eq!(
        fs::read_to_string(other.join("claude/memory/-h-git-a/MEMORY.md")).unwrap(),
        "- idx\n- local\n"
    );
}

#[test]
fn an_unreadable_event_log_stops_the_first_run_instead_of_starting_at_head() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rel = "claude/memory/-h-git-a/one.md";
    fs::write(fx.repo.join(rel), "committed by hand\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "by hand"]);
    git(&fx, &["update-ref", "-d", "refs/memsaga/recorded"]);
    // A directory where the log should be: unreadable whatever the
    // permissions (root reads a mode-000 file).
    let log = fx.repo.join(".git/memsaga/events.jsonl");
    let kept = fx.repo.join(".git/memsaga/events-kept");
    fs::rename(&log, &kept).unwrap();
    fs::create_dir(&log).unwrap();
    let out = cmd(&fx).arg("sweep").output().unwrap();
    fs::remove_dir(&log).unwrap();
    fs::rename(&kept, &log).unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(
        git(&fx, &["show", &format!("HEAD:{rel}")]),
        "committed by hand\n"
    );
}

#[test]
fn a_switch_to_unrelated_history_stops_instead_of_being_recorded() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rel = "claude/memory/-h-git-a/one.md";
    // A branch with no common history, holding a newer version.
    git_at(&fx.repo, &["checkout", "-q", "--orphan", "elsewhere"]);
    fs::write(fx.repo.join(rel), "on the unrelated branch\n").unwrap();
    git_at(&fx.repo, &["add", "-A"]);
    git_at(&fx.repo, &["commit", "-q", "-m", "unrelated"]);
    let out = cmd(&fx).arg("sweep").output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("shares no history"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(fx.repo.join(rel)).unwrap(),
        "on the unrelated branch\n"
    );
}

#[test]
fn a_write_is_refused_when_memsaga_cannot_check_the_repository_first() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rel = "claude/memory/-h-git-a/one.md";
    // HEAD moved by hand, and a conflict left half-way: reconciling stops.
    fs::write(fx.repo.join(rel), "stashed\n").unwrap();
    git_at(&fx.repo, &["stash", "-q"]);
    fs::write(fx.repo.join(rel), "committed by hand\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "by hand"]);
    let pop = std::process::Command::new("git")
        .arg("-C")
        .arg(&fx.repo)
        .args(["stash", "pop", "-q"])
        .output()
        .unwrap();
    assert!(!pop.status.success(), "the pop was meant to conflict");
    let one = live_one(&fx);
    let reason = denied(&hook(&fx, &pre_tool("Write", &one, "s1"))).expect("refused");
    assert!(reason.contains("could not bring in"), "{reason}");
    // A Read still goes ahead.
    assert_eq!(denied(&hook(&fx, &pre_tool("Read", &one, "s1"))), None);
}

#[test]
fn an_explicit_backfill_never_replays_over_a_file_waiting_for_the_live_side() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    let rel = "claude/memory/-h-git-a/one.md";
    // A commit by hand: the newer version waits for the live side.
    fs::write(fx.repo.join(rel), "newer, by hand\n").unwrap();
    git_at(&fx.repo, &["commit", "-q", "-am", "by hand"]);
    run(&fx, &["sweep"]);
    assert!(status_json(&fx)["incoming"][rel].is_object());
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    run(&fx, &["backfill"]);
    run(&fx, &["sync"]);
    assert_eq!(fs::read_to_string(&one).unwrap(), "newer, by hand\n");
}

#[test]
fn a_write_is_refused_while_a_change_to_the_file_cannot_be_brought_in() {
    // A commit by hand turned the repository copy into a link: settle skips
    // it, so the live file is not up to date and a Write must wait.
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let rel = "claude/memory/-h-git-a/one.md";
    fs::remove_file(fx.repo.join(rel)).unwrap();
    std::os::unix::fs::symlink("MEMORY.md", fx.repo.join(rel)).unwrap();
    git_at(&fx.repo, &["add", "-A"]);
    git_at(&fx.repo, &["commit", "-q", "-m", "a link by hand"]);
    let one = live_one(&fx);
    let reason = denied(&hook(&fx, &pre_tool("Write", &one, "s1"))).expect("refused");
    assert!(reason.contains("could not bring in"), "{reason}");
    assert_eq!(denied(&hook(&fx, &pre_tool("Read", &one, "s1"))), None);
}

/// Whether file modes are enforced here. A root user ignores them, so the
/// permission tests cannot test anything: they fail, unless
/// `MEMSAGA_TEST_AS_ROOT=1` says to skip them on purpose (a passing test
/// must not hide that it tested nothing).
fn modes_enforced(dir: &Path) -> bool {
    let probe = dir.join(".mode-probe");
    fs::write(&probe, "x").unwrap();
    chmod(&probe, 0o000);
    let enforced = fs::read(&probe).is_err();
    chmod(&probe, 0o644);
    fs::remove_file(&probe).unwrap();
    assert!(
        enforced || std::env::var_os("MEMSAGA_TEST_AS_ROOT").is_some(),
        "file modes are not enforced for this user (root?): run as a normal user, or set MEMSAGA_TEST_AS_ROOT=1 to skip the permission tests"
    );
    enforced
}

fn chmod(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

/// What the reporter prints now (the `systemMessage` text), or "".
fn report(fx: &Fx) -> String {
    let out = run(fx, &["report"]);
    if out.trim().is_empty() {
        return String::new();
    }
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    v["systemMessage"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_nested_git_repository_is_mirrored_on_neither_side() {
    let fx = fixture("turn", "");
    // Mirrored before it became a repository of its own.
    write(&fx.claude.join("skills/proj/old.md"), "old\n");
    run(&fx, &["init", "--no-backfill"]);
    assert!(head_files(&fx).contains(&"claude/skills/proj/old.md".to_string()));
    // Now a clone: `.git` (here a file, as in a worktree) and new files.
    write(&fx.claude.join("skills/proj/.git"), "gitdir: /elsewhere\n");
    write(&fx.claude.join("skills/proj/new.md"), "new\n");
    fs::remove_file(fx.claude.join("skills/proj/old.md")).unwrap();
    // A clone with a real `.git` folder, never mirrored.
    write(
        &fx.claude.join("skills/clone/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    write(&fx.claude.join("skills/clone/a.md"), "a\n");
    // A configured folder that is a repository itself.
    write(
        &fx.claude.join("agents/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    write(&fx.claude.join("agents/x.md"), "x\n");
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(
        !files
            .iter()
            .any(|f| f.starts_with("claude/skills/clone") || f.starts_with("claude/agents")),
        "{files:?}"
    );
    // Neither copied into nor deleted from.
    assert!(
        files.contains(&"claude/skills/proj/old.md".to_string()),
        "{files:?}"
    );
    assert!(
        !files.contains(&"claude/skills/proj/new.md".to_string()),
        "{files:?}"
    );
    assert!(!fx.repo.join("claude/skills/proj/.git").exists());
    let v = status_json(&fx);
    let nested: Vec<&str> = v["nested_repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(
        nested,
        ["claude/agents", "claude/skills/clone", "claude/skills/proj"]
    );
    assert!(report(&fx).contains("git repositories of their own"));
    // Work inside a clone (a fetch, an edit) does not start a sweep.
    let events = || fs::read_to_string(fx.repo.join(".git/memsaga/events.jsonl")).unwrap();
    let before = events();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    write(&fx.claude.join("skills/clone/a.md"), "a, edited\n");
    write(&fx.claude.join("skills/clone/.git/FETCH_HEAD"), "x\n");
    hook(&fx, &stop("s1"));
    assert_eq!(events(), before);
}

#[test]
fn a_git_copy_left_in_the_repository_is_moved_aside_and_sweeps_go_on() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // What an older version left: the copy of a clone whose live folder is
    // gone, with its `.git` (read-only packs included).
    write(
        &fx.repo.join("claude/skills/gone/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    write(
        &fx.repo.join("claude/skills/gone/.git/objects/pack/p.pack"),
        "pack\n",
    );
    chmod(
        &fx.repo.join("claude/skills/gone/.git/objects/pack/p.pack"),
        0o444,
    );
    write(&fx.repo.join("claude/skills/gone/f.md"), "f\n");
    // And the copy of a clone that is still there live.
    write(
        &fx.claude.join("skills/kept/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    write(
        &fx.repo.join("claude/skills/kept/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    assert!(head_files(&fx).contains(&"claude/skills/foo/more.md".to_string()));
    assert!(!fx.repo.join("claude/skills/gone").exists());
    assert!(!fx.repo.join("claude/skills/kept").exists());
    let stale = fx.repo.join(".git/memsaga/stale");
    let moved: Vec<PathBuf> = walk(&stale);
    for want in [
        "claude/skills/gone/.git/objects/pack/p.pack",
        "claude/skills/gone/f.md",
        "claude/skills/kept/.git/HEAD",
    ] {
        assert!(
            moved.iter().any(|p| p.ends_with(want)),
            "{want} in {moved:?}"
        );
    }
    let v = status_json(&fx);
    assert_eq!(v["mirror_errors"].as_array().unwrap().len(), 0, "{v}");
    assert!(v["sweep_error"].is_null(), "{v}");
}

#[test]
fn read_only_files_are_mirrored_and_updated() {
    let fx = fixture("turn", "");
    let ro = fx.claude.join("skills/foo/ro.md");
    write(&ro, "v1\n");
    chmod(&ro, 0o444);
    run(&fx, &["init", "--no-backfill"]);
    let copy = fx.repo.join("claude/skills/foo/ro.md");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o200, 0o200, "the copy is owner-writable: {mode:o}");
    }
    // A copy an older version left read-only, then the live file changes.
    chmod(&copy, 0o444);
    chmod(&ro, 0o644);
    write(&ro, "v2, longer\n");
    chmod(&ro, 0o444);
    hook(&fx, &stop("s1"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/foo/ro.md"]),
        "v2, longer\n"
    );
    let v = status_json(&fx);
    assert_eq!(v["mirror_errors"].as_array().unwrap().len(), 0, "{v}");
}

#[test]
fn one_file_that_cannot_be_read_does_not_stop_the_sweep() {
    let fx = fixture("turn", "");
    if !modes_enforced(fx.repo.parent().unwrap()) {
        return; // a root user, with MEMSAGA_TEST_AS_ROOT set (see modes_enforced)
    }
    write(&fx.claude.join("skills/locked/inside.md"), "inside\n");
    write(&fx.claude.join("skills/foo/secret.md"), "s\n");
    run(&fx, &["init", "--no-backfill"]);
    let locked = fx.claude.join("skills/locked");
    let secret = fx.claude.join("skills/foo/secret.md");
    write(&secret, "s, changed\n");
    chmod(&secret, 0o000);
    // Its repository copy read-only too: replacing it must not lose it.
    chmod(&fx.repo.join("claude/skills/foo/secret.md"), 0o444);
    chmod(&locked, 0o000);
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    // The rest is committed; nothing under the unreadable folder reads as deleted.
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"claude/skills/locked/inside.md".to_string()),
        "{files:?}"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/foo/secret.md"]),
        "s\n"
    );
    let v = status_json(&fx);
    let paths: Vec<&str> = v["mirror_errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["claude/skills/foo/secret.md", "claude/skills/locked"],
        "{v}"
    );
    assert!(v["sweep_error"].is_null(), "{v}");
    let line = report(&fx);
    assert!(line.contains("2 paths could not be mirrored"), "{line}");
    assert!(!report(&fx).contains("could not be mirrored"));
    // Fixed by a chmod, which changes no mtime: the retry finds it.
    chmod(&secret, 0o644);
    chmod(&locked, 0o755);
    hook(&fx, &stop("s1"));
    assert_eq!(
        status_json(&fx)["mirror_errors"].as_array().unwrap().len(),
        2
    );
    // Everything live, the config and the repository's own top-level
    // files older than a marker 700 s old: only
    // the retry can start this sweep.
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(800);
    for p in walk(fx.claude.parent().unwrap()).into_iter().chain([
        fx.claude.parent().unwrap().to_path_buf(),
        fx.cfg.clone(),
        fx.repo.join(".gitattributes"),
    ]) {
        if p.symlink_metadata()
            .is_ok_and(|m| !m.file_type().is_symlink())
        {
            fs::File::open(&p).unwrap().set_modified(long_ago).unwrap();
        }
    }
    let last = fx.repo.join(".git/memsaga/last-sweep");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(700);
    fs::File::options()
        .write(true)
        .open(&last)
        .unwrap()
        .set_modified(old)
        .unwrap();
    hook(&fx, &stop("s1"));
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/foo/secret.md"]),
        "s, changed\n"
    );
    assert_eq!(
        status_json(&fx)["mirror_errors"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn a_failing_sweep_is_reported_until_one_succeeds() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    report(&fx);
    let incoming = fx.repo.join(".git/memsaga/incoming.json");
    fs::write(&incoming, "{ not json").unwrap();
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let v = status_json(&fx);
    let since = v["sweep_error"]["since"].as_str().unwrap().to_string();
    assert!(
        v["sweep_error"]["message"]
            .as_str()
            .unwrap()
            .contains("incoming"),
        "{v}"
    );
    let line = report(&fx);
    assert!(line.contains("sweeps have been failing since"), "{line}");
    assert_eq!(report(&fx), "", "said once");
    // A second failure keeps the time of the first.
    hook(&fx, &stop("s1"));
    assert_eq!(status_json(&fx)["sweep_error"]["since"], since.as_str());
    fs::remove_file(&incoming).unwrap();
    hook(&fx, &stop("s1"));
    assert!(status_json(&fx)["sweep_error"].is_null());
    assert!(report(&fx).contains("sweeps are committing again"));
    assert!(head_files(&fx).contains(&"claude/skills/foo/more.md".to_string()));
    // A failure past the lock (the index cannot be written) is kept too.
    let index = fx.repo.join("index.md");
    fs::remove_file(&index).unwrap();
    write(&index.join("in-the-way"), "x\n");
    write(&fx.claude.join("skills/foo/more.md"), "more, again\n");
    hook(&fx, &stop("s1"));
    assert!(status_json(&fx)["sweep_error"].is_object());
    fs::remove_dir_all(&index).unwrap();
    hook(&fx, &stop("s1"));
    assert!(status_json(&fx)["sweep_error"].is_null());
}

#[test]
fn a_file_over_the_size_limit_is_left_out_and_its_repository_copy_kept() {
    let fx = fixture("turn", "max_file_mb = 1\n");
    let big = fx.claude.join("skills/foo/big.bin");
    write(&big, "small\n");
    run(&fx, &["init", "--no-backfill"]);
    fs::write(&big, vec![b'x'; (1 << 20) + 1]).unwrap();
    write(
        &fx.claude.join("skills/foo/new-big.bin"),
        &"y".repeat((1 << 20) + 1),
    );
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(
        !files.contains(&"claude/skills/foo/new-big.bin".to_string()),
        "{files:?}"
    );
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/foo/big.bin"]),
        "small\n"
    );
    let v = status_json(&fx);
    let large: Vec<&str> = v["too_large"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        large,
        ["claude/skills/foo/big.bin", "claude/skills/foo/new-big.bin"]
    );
    assert!(report(&fx).contains("larger than max_file_mb"));
    assert!(!report(&fx).contains("max_file_mb"), "said once");
}

#[test]
fn a_change_from_elsewhere_inside_a_nested_repository_is_not_brought_in() {
    let fx = fixture("turn", "");
    write(&fx.claude.join("skills/proj/a.md"), "a\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    // Here it became a clone; elsewhere the mirrored copy is edited.
    write(
        &fx.claude.join("skills/proj/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    push_from_other(&other, "claude/skills/proj/a.md", Some("from elsewhere\n"));
    // Recorded by a sweep after a pull by hand: nothing queued.
    git_at(&fx.repo, &["pull", "-q", "--no-rebase", "origin", "HEAD"]);
    run(&fx, &["sweep"]);
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(fx.claude.join("skills/proj/a.md")).unwrap(),
        "a\n"
    );
    let v = status_json(&fx);
    assert!(v["incoming"].as_object().unwrap().is_empty(), "{v}");
}

#[test]
fn a_pull_over_unresolved_conflicts_merges_nothing_and_names_them() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/CLAUDE.md", Some("# from github\n"));
    // Unresolved conflict entries in the index (what a `git stash pop` that
    // conflicted leaves), with HEAD where memsaga recorded it, so nothing
    // but the merge itself meets them.
    let rel = "claude/skills/foo/SKILL.md";
    let blob = |text: &str| {
        let mut c = std::process::Command::new("git")
            .arg("-C")
            .arg(&fx.repo)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        String::from_utf8(c.wait_with_output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string()
    };
    let info = format!(
        "0 {zero}\t{rel}\n100644 {} 1\t{rel}\n100644 {} 2\t{rel}\n100644 {} 3\t{rel}\n",
        blob("base\n"),
        blob("ours\n"),
        blob("theirs\n"),
        zero = "0".repeat(40)
    );
    let mut c = std::process::Command::new("git")
        .arg("-C")
        .arg(&fx.repo)
        .args(["update-index", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        c.stdin.take().unwrap().write_all(info.as_bytes()).unwrap();
    }
    assert!(c.wait().unwrap().success());
    assert!(!git(&fx, &["ls-files", "-u"]).is_empty());
    // `pull` (what the hooks run) merges without sweeping first.
    let out = cmd(&fx).arg("pull").output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unresolved conflicts"), "{err}");
    // Nothing merged, and the conflict is left as it was.
    assert!(!git(&fx, &["ls-files", "-u"]).is_empty());
    assert!(!git(&fx, &["show", "HEAD:claude/CLAUDE.md"]).contains("# from github"));
}

#[test]
fn backfill_refuses_while_the_clone_has_changes_no_sweep_recorded() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    let rel = "claude/memory/-h-git-a/one.md";
    fs::write(fx.repo.join(rel), "a hand edit, not committed\n").unwrap();
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = cmd(&fx).arg("backfill").output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("run `memsaga sweep` first"), "{err}");
    assert_eq!(
        fs::read_to_string(fx.repo.join(rel)).unwrap(),
        "a hand edit, not committed\n"
    );
}

#[test]
fn a_backfill_group_that_fails_to_commit_puts_its_files_back() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let hook_path = fx.repo.join(".git/hooks/pre-commit");
    write(&hook_path, "#!/bin/sh\nexit 1\n");
    chmod(&hook_path, 0o755);
    let out = cmd(&fx).arg("backfill").output().unwrap();
    assert!(!out.status.success());
    let rel = "claude/memory/-h-git-a/one.md";
    assert_eq!(fs::read_to_string(fx.repo.join(rel)).unwrap(), "fact\n");
    assert_eq!(git(&fx, &["status", "--porcelain"]), "");
}

#[test]
fn a_folder_replaced_by_a_link_keeps_the_git_copy_inside_it() {
    let fx = fixture("turn", "");
    write(&fx.claude.join("agents/a.md"), "a\n");
    run(&fx, &["init", "--no-backfill"]);
    // What an older version left deep inside a mirrored folder.
    write(
        &fx.repo.join("claude/agents/sub/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    // The live folder becomes a link (as the second account's skills are).
    fs::remove_dir_all(fx.claude.join("agents")).unwrap();
    fs::create_dir_all(fx.claude.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(fx.claude.join("elsewhere"), fx.claude.join("agents")).unwrap();
    hook(&fx, &stop("s1"));
    assert!(fx
        .repo
        .join("claude/agents")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
    let moved = walk(&fx.repo.join(".git/memsaga/stale"));
    assert!(
        moved
            .iter()
            .any(|p| p.ends_with("claude/agents/sub/.git/HEAD")),
        "{moved:?}"
    );
}

#[test]
fn a_change_queued_before_its_folder_became_a_repository_is_dropped() {
    let fx = fixture("turn", "");
    write(&fx.claude.join("skills/proj/a.md"), "a\n");
    run(&fx, &["init", "--no-backfill"]);
    let (_origin, other) = with_origin(&fx);
    push_from_other(&other, "claude/skills/proj/a.md", Some("from elsewhere\n"));
    // A pull by hand, recorded by the next sweep: queued for the live side.
    git_at(&fx.repo, &["pull", "-q", "--no-rebase", "origin", "HEAD"]);
    run(&fx, &["sweep"]);
    assert!(status_json(&fx)["incoming"]["claude/skills/proj/a.md"].is_object());
    // Then the live folder becomes a clone.
    write(
        &fx.claude.join("skills/proj/.git/HEAD"),
        "ref: refs/heads/main\n",
    );
    run(&fx, &["sync"]);
    assert_eq!(
        fs::read_to_string(fx.claude.join("skills/proj/a.md")).unwrap(),
        "a\n"
    );
    assert!(status_json(&fx)["incoming"].as_object().unwrap().is_empty());
}

#[test]
fn backfill_takes_an_edit_over_a_preview_copy_for_a_hand_edit() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    fs::write(&one, "fact, newer\n").unwrap();
    run(&fx, &["diff"]); // leaves memsaga's own uncommitted copy
    let rel = "claude/memory/-h-git-a/one.md";
    fs::write(fx.repo.join(rel), "edited over the preview\n").unwrap();
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = cmd(&fx).arg("backfill").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(
        fs::read_to_string(fx.repo.join(rel)).unwrap(),
        "edited over the preview\n"
    );
}

#[test]
fn a_root_that_cannot_be_listed_deletes_nothing_from_the_repository() {
    let fx = fixture("turn", "");
    if !modes_enforced(fx.repo.parent().unwrap()) {
        return; // a root user, with MEMSAGA_TEST_AS_ROOT set (see modes_enforced)
    }
    run(&fx, &["init", "--no-backfill"]);
    let before = head_files(&fx);
    chmod(&fx.claude, 0o000);
    write(
        &fx.work.join("projects/-h-git-a/memory/w.md"),
        "work fact, changed\n",
    );
    hook(&fx, &stop("s1"));
    chmod(&fx.claude, 0o755);
    let after = head_files(&fx);
    for f in before.iter().filter(|f| f.starts_with("claude/")) {
        assert!(after.contains(f), "{f} deleted: {after:?}");
    }
    assert_eq!(
        git(&fx, &["show", "HEAD:claude-work/memory/-h-git-a/w.md"]),
        "work fact, changed\n"
    );
}

#[test]
fn a_folder_that_became_a_file_too_large_to_mirror_keeps_its_contents() {
    let fx = fixture("turn", "max_file_mb = 1\n");
    write(&fx.claude.join("skills/proj/notes.md"), "notes\n");
    run(&fx, &["init", "--no-backfill"]);
    fs::remove_dir_all(fx.claude.join("skills/proj")).unwrap();
    fs::write(fx.claude.join("skills/proj"), vec![b'x'; (1 << 20) + 1]).unwrap();
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"claude/skills/proj/notes.md".to_string()),
        "{files:?}"
    );
}

#[test]
fn a_memory_folder_that_cannot_be_listed_is_kept_in_the_repository() {
    let fx = fixture("turn", "");
    if !modes_enforced(fx.repo.parent().unwrap()) {
        return; // a root user, with MEMSAGA_TEST_AS_ROOT set (see modes_enforced)
    }
    run(&fx, &["init", "--no-backfill"]);
    let memory = fx.claude.join("projects/-h-git-a/memory");
    chmod(&memory, 0o000);
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    chmod(&memory, 0o755);
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"claude/memory/-h-git-a/one.md".to_string()),
        "{files:?}"
    );
    // A project folder that can be read but not searched (0400): its
    // memory folder's kind cannot be read.
    let project = fx.claude.join("projects/-h-git-a");
    chmod(&project, 0o400);
    write(&fx.claude.join("skills/foo/more.md"), "more, again\n");
    hook(&fx, &stop("s1"));
    chmod(&project, 0o755);
    let files = head_files(&fx);
    assert_eq!(
        git(&fx, &["show", "HEAD:claude/skills/foo/more.md"]),
        "more, again\n"
    );
    assert!(
        files.contains(&"claude/memory/-h-git-a/one.md".to_string()),
        "{files:?}"
    );
}

#[test]
fn backfill_refuses_over_a_deletion_staged_by_hand() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    let one = live_one(&fx);
    fs::write(&one, "fact, newer\n").unwrap();
    run(&fx, &["diff"]); // memsaga's own uncommitted copy
    let rel = "claude/memory/-h-git-a/one.md";
    git(&fx, &["rm", "-q", "--cached", rel]);
    let transcript = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:00:00.000Z\",\"sessionId\":\"s-old\",\"cwd\":\"/h/git/a\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\",\"content\":\"v1 fact\\n\"}}}}]}}}}\n",
        one.display()
    );
    write(
        &fx.claude.join("projects/-h-git-a/0000-session.jsonl"),
        &transcript,
    );
    let out = cmd(&fx).arg("backfill").output().unwrap();
    assert!(!out.status.success());
    assert!(!git(&fx, &["ls-files", "--", rel]).contains("one.md"));
}

#[test]
fn memsagas_own_leftovers_are_never_committed_and_are_removed() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // What a stop at the wrong moment, or a cleanup that failed, leaves.
    write(
        &fx.repo.join("claude/skills/.memsaga-old-1-proj/notes.md"),
        "old\n",
    );
    write(
        &fx.repo.join("claude/skills/foo/.memsaga-tmp-1-2"),
        "half\n",
    );
    write(&fx.repo.join("claude/.memsaga-old-1-agents/a.md"), "old\n");
    // One no sweep cleans (outside every root's subtree): staging alone keeps it out.
    write(&fx.repo.join(".memsaga-tmp-9-9"), "half\n");
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(!files.iter().any(|f| f.contains(".memsaga-")), "{files:?}");
    for p in [
        "claude/skills/.memsaga-old-1-proj",
        "claude/skills/foo/.memsaga-tmp-1-2",
        "claude/.memsaga-old-1-agents",
    ] {
        assert!(!fx.repo.join(p).exists(), "{p} left behind");
    }
}

#[test]
fn a_leftover_already_staged_is_taken_out_of_the_index() {
    let fx = fixture("turn", "");
    run(&fx, &["init", "--no-backfill"]);
    // An earlier version's sweep staged a leftover, then stopped before its commit.
    let rel = "claude/skills/.memsaga-old-1-proj/notes.md";
    write(&fx.repo.join(rel), "old\n");
    git(&fx, &["add", "--", rel]);
    write(&fx.claude.join("skills/foo/more.md"), "more\n");
    hook(&fx, &stop("s1"));
    let files = head_files(&fx);
    assert!(
        files.contains(&"claude/skills/foo/more.md".to_string()),
        "{files:?}"
    );
    assert!(!files.iter().any(|f| f.contains(".memsaga-")), "{files:?}");
    assert_eq!(git(&fx, &["diff", "--cached", "--name-only"]), "");
}
