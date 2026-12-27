// Token-wise port of TokenTracker's exec classifier (categorizer-utils.js:
// inferExecCommandKind). What is kept of a command is our own rule (ADR-0011).
// The regex table is re-expressed over whitespace tokens (trailing ;&|
// trimmed per token); rule ORDER is preserved — the git/http "anywhere"
// rules fire before file_mutation/shell_inspect/compound. The unit tests
// pin equivalence on the rule table's canonical commands.

fn shell_words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if q == '"' && c == '\\' {
                    if let Some(n) = chars.next() {
                        // A shell drops it only before these. Where it stays, the word is
                        // opaque: `bash -lc "A=x\ y ls"`.
                        if !"$`\"\\".contains(n) {
                            cur.push(c);
                        }
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => {
                // After a backslash a quote opens nothing: `'it'\''s'`.
                if (c == '"' || c == '\'') && !cur.ends_with('\\') {
                    quote = Some(c);
                } else if c.is_ascii_whitespace() {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                } else {
                    cur.push(c);
                }
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// bash|sh|zsh|fish -lc "<inner>" unwraps to the inner command's words;
// rtk|env|command|xcrun prefixes are stripped recursively.
fn unwrap_shell(words: Vec<String>) -> Vec<String> {
    if words.len() >= 3
        && matches!(words[0].as_str(), "bash" | "sh" | "zsh" | "fish")
        && words[1] == "-lc"
    {
        return shell_words(&words[2..].join(" "));
    }
    if words.len() >= 2 && matches!(words[0].as_str(), "rtk" | "env" | "command" | "xcrun") {
        return unwrap_shell(words[1..].to_vec());
    }
    words
}

fn basename(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

// `shell_words` knows quotes and nothing else of the shell. From a word with other
// syntax in it on, nobody can tell which words are still the command's own:
// `A=$(grep x f)`, `A=1;echo x`, `A=x\ y ls`, `cat -<<EOF`.
fn opaque(w: &str) -> bool {
    tok(w).contains(['(', '`', '{', '<', '>', ';', '&', '|', '\\', '#'])
}

// All the Ledger may keep of a word (ADR-0011): a plain name of up to 32 characters or
// a path of up to 200. ASCII, because a Chinese sentence has no spaces to tell it by.
fn plain(w: &str) -> Option<&str> {
    let w = tok(w);
    let max = if w.contains('/') { 200 } else { 32 };
    let fits = w.char_indices().all(|(i, c)| {
        // The colon of `C:/Users` is part of a path.
        c.is_ascii_alphanumeric() || "._-/~@+".contains(c) || (i == 1 && w[i..].starts_with(":/"))
    });
    (fits && !w.is_empty() && !w.starts_with('-') && w.len() <= max).then_some(w)
}

// The program's name, and that name plus the first argument that is neither a flag nor
// an assignment, where that is plain.
fn signature<'a>(words: impl Iterator<Item = &'a str>) -> (String, String) {
    let mut words = words.take_while(|w| !opaque(w));
    // `FOO=1 git add` runs git.
    let first = words.find(|w| !w.contains('=') && !tok(w).is_empty()).unwrap_or_default();
    let Some(exe) = plain(basename(first)) else {
        return ("unknown".to_string(), "unknown".to_string());
    };
    // Text, a pattern, a script or a web address comes first here. After `export` an
    // earlier version could store a word of the value: `export K=$(grep x f)`.
    let content = matches!(
        exe,
        "echo" | "printf" | "grep" | "egrep" | "fgrep" | "rg" | "sed" | "awk" | "perl" | "jq"
            | "curl" | "wget" | "export"
    );
    // `ls; rm x`: the next word is another command's.
    let ends = tok(first) != first;
    // `make CC=gcc all`, but not the `=` of `KEY = x` or of an address with a query.
    let assigns = |w: &str| w.split_once('=').is_some_and(|(name, _)| plain(name).is_some());
    match words.find(|w| !w.starts_with('-') && !assigns(w)).and_then(plain) {
        Some(arg) if !content && !ends => (exe.to_string(), format!("{exe} {arg}")),
        _ => (exe.to_string(), exe.to_string()),
    }
}

pub fn exec_exe(cmd: &str) -> String {
    signature(unwrap_shell(shell_words(cmd)).iter().map(String::as_str)).0
}

pub fn exec_cmd(cmd: &str) -> String {
    signature(unwrap_shell(shell_words(cmd)).iter().map(String::as_str)).1
}

/// The same for a pair that 0.4.7 or an earlier version stored. The command line is gone,
/// so `exe` and what follows it in `cmd` stand for its words. Those versions could take
/// part of an assigned value for the program: `k=ab/cd; ls` left `cd;` as `exe`, and
/// `K=$(grep ab f)` left `ab`, after a `cmd` that opens with `K=$(grep`.
pub fn restated(exe: &str, cmd: &str) -> (String, String) {
    let arg = cmd.strip_prefix(exe).and_then(|rest| rest.strip_prefix(' '));
    let value = plain(exe) != Some(exe) || (arg.is_none() && cmd.split(' ').any(opaque));
    signature([exe].into_iter().chain(arg).filter(|_| !value))
}

// Trailing shell punctuation glued to a token ("ls;", "grep|") must not
// defeat first-word rules.
fn tok(w: &str) -> &str {
    w.trim_end_matches([';', '&', '|'])
}

pub fn exec_kind(raw: &str) -> &'static str {
    let cmd = raw.trim();
    let words: Vec<String> = shell_words(cmd).iter().map(|w| tok(w).to_string()).collect();
    let w0 = words.first().map(String::as_str).unwrap_or("");
    let w1 = words.get(1).map(String::as_str).unwrap_or("");
    let w2 = words.get(2).map(String::as_str).unwrap_or("");

    // package-manager rules (order matters: build before test etc.)
    if matches!(w0, "npm" | "yarn" | "pnpm") {
        let arg = if w1 == "run" { w2 } else { w1 };
        let is_build =
            arg == "build" || arg.starts_with("build:") || arg.ends_with(":build");
        if is_build {
            return "build";
        }
        if w1 == "test" || (w1 == "run" && w2.contains("test")) {
            return "test";
        }
        if w1 == "run" && w2 == "typecheck" {
            return "typecheck";
        }
        if matches!(w1, "install" | "add" | "ci") {
            return "dependency";
        }
        if matches!(w1, "pack" | "publish" | "version") {
            return "package";
        }
        if w1 == "run" && (matches!(w2, "dev" | "serve" | "start") || w2.contains("dev")) {
            return "dev_server";
        }
    }
    let pair = |a: &str, bs: &[&str]| {
        words.windows(2).any(|w| w[0] == a && bs.contains(&w[1].as_str()))
    };
    if pair("node", &["--check"]) {
        return "syntax_check";
    }
    if w0 == "node" && (w1 == "-e" || (w1 == "--input-type=module" && w2 == "-e")) {
        return "node_eval";
    }
    if w0 == "node"
        && words.iter().any(|w| {
            w.contains("query") || w.contains("analyze") || w.contains("report")
        })
    {
        return "node_cli";
    }
    if w0 == "git" && w1 == "status" {
        return "git_status";
    }
    if pair("git", &["push", "pull", "fetch", "clone"]) {
        return "git_remote";
    }
    if pair("git", &["add", "commit", "branch", "config", "remote", "restore"]) {
        return "git_local";
    }
    if words.iter().any(|w| w == "curl" || w == "wget") {
        return "http";
    }
    if matches!(w0, "ps" | "pgrep" | "pkill" | "kill" | "lsof") {
        return "process";
    }
    if w0 == "tmux" {
        return "terminal";
    }
    if matches!(w0, "open" | "osascript") {
        return "browser_control";
    }
    if matches!(w0, "rm" | "mkdir" | "touch" | "chmod" | "cp" | "mv") {
        return "file_mutation";
    }
    if matches!(w0, "pwd" | "ls" | "test") {
        return "shell_inspect";
    }
    // ponytail: raw-string scan — quoted separators misclassify as compound;
    // tokenize if facet accuracy ever matters.
    if cmd.contains(';') || cmd.contains('&') || cmd.contains('|') {
        return "compound";
    }
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_match_the_ported_rule_table() {
        assert_eq!(exec_kind("npm run build"), "build");
        assert_eq!(exec_kind("pnpm run app:build"), "build");
        assert_eq!(exec_kind("npm test"), "test");
        assert_eq!(exec_kind("npm run test:unit"), "test");
        assert_eq!(exec_kind("npm run typecheck"), "typecheck");
        assert_eq!(exec_kind("npm install"), "dependency");
        assert_eq!(exec_kind("npm publish"), "package");
        assert_eq!(exec_kind("npm run dev"), "dev_server");
        assert_eq!(exec_kind("node --check foo.js"), "syntax_check");
        assert_eq!(exec_kind("node -e 'console.log(1)'"), "node_eval");
        assert_eq!(exec_kind("node scripts/report.js"), "node_cli");
        assert_eq!(exec_kind("git status"), "git_status");
        assert_eq!(exec_kind("git push origin main"), "git_remote");
        assert_eq!(exec_kind("git add ."), "git_local");
        // The anywhere-rules fire before file_mutation/compound.
        assert_eq!(exec_kind("rm x && git add ."), "git_local");
        assert_eq!(exec_kind("echo hi | curl -d @- http://x"), "http");
        assert_eq!(exec_kind("ps aux"), "process");
        assert_eq!(exec_kind("tmux ls"), "terminal");
        assert_eq!(exec_kind("open http://x"), "browser_control");
        assert_eq!(exec_kind("rm -rf dist"), "file_mutation");
        assert_eq!(exec_kind("ls; echo done"), "shell_inspect");
        assert_eq!(exec_kind("cd a && npx tsc"), "compound");
        assert_eq!(exec_kind("cd /some/where"), "unknown");
        assert_eq!(exec_kind(""), "unknown");
        assert_eq!(exec_kind("npx vitest"), "unknown");
    }

    #[test]
    fn exe_and_signature_unwrap_and_skip_flags_and_vars() {
        assert_eq!(exec_exe("git add ."), "git");
        assert_eq!(exec_exe("/usr/bin/python3 x.py"), "python3");
        assert_eq!(exec_exe("bash -lc \"git add .\""), "git");
        assert_eq!(exec_exe("env FOO=1 git add"), "git");
        assert_eq!(exec_exe(""), "unknown");
        assert_eq!(exec_cmd("git add ."), "git add");
        assert_eq!(exec_cmd("npx vitest run"), "npx vitest");
        assert_eq!(exec_cmd("cargo test --release e2e"), "cargo test");
        assert_eq!(exec_cmd("TZ=UTC npm test"), "npm test");
        assert_eq!(exec_cmd("env TZ=UTC npm test"), "npm test");
        assert_eq!(exec_cmd("sqlite3"), "sqlite3");
        assert_eq!(exec_cmd("grep -rn foo src"), "grep");
    }

    fn signature_of(cmd: &str) -> (String, String) {
        (exec_exe(cmd), exec_cmd(cmd))
    }

    #[test]
    fn a_signature_is_a_program_and_one_plain_argument() {
        let longest = ["a".repeat(32), format!("/{}", "a".repeat(199))];
        for (cmd, exe, arg) in [
            ("cat -n ~/a-client/prod_1.env", "cat", "~/a-client/prod_1.env"),
            ("cat 'C:/Users/me/a+b@2.txt'", "cat", "C:/Users/me/a+b@2.txt"),
            ("KEY='two words' key=1 ; /usr/bin/git status; ls", "git", "status"),
            ("make CC=gcc all", "make", "all"),
            ("bash -lc \"KEY=\\\"two words\\\" git status\"", "git", "status"),
            ("cd; ls", "cd", ""),
            ("a:b", "unknown", ""),
            ("X=$(date) run", "unknown", ""),
            (&format!("run {}", longest[0]), "run", &longest[0]),
            (&format!("run {}a", longest[0]), "run", ""),
            (&format!("run {}", longest[1]), "run", &longest[1]),
            (&format!("run {}a", longest[1]), "run", ""),
            (&format!("{}a", longest[0]), "unknown", ""),
        ] {
            let kept = signature_of(cmd);
            assert_eq!(kept, (exe.to_string(), format!("{exe} {arg}").trim().to_string()), "{cmd}");
            assert_eq!(restated(&kept.0, &kept.1), kept, "it would be rewritten at every start");
        }
        for c in " !\"#$%&()*,:;<=>?[\\]^`{|}".chars() {
            assert_eq!(exec_cmd(&format!("run 'a{c}b'")), "run", "{c:?} is not plain");
        }
    }

    #[test]
    fn no_content_of_a_command_reaches_its_signature() {
        for cmd in [
            "python3 -c 'import os; SECRET()'",
            "python3 -c 'import os' SECRET",
            "python3 -c SECRET=1",
            "python3 -c 'x = 1' SECRET",
            "python3 - <<EOF\nSECRET words\nEOF",
            "python3 -<<EOF\nSECRET words\nEOF",
            "node -e \"\nSECRET\n\"",
            "open https://x.example/SECRET",
            "open 'https://x.example/?a=b' SECRET",
            "say \u{6703}\u{8b70}SECRET",
            // An assigned value, and what a shell would still count as part of one.
            "KEY=SECRET run",
            "KEY = SECRET",
            "KEY =SECRET",
            "key='my SECRET words' run",
            "key=ab/SECRET; run",
            "KEY=ab/SECRET== run",
            "KEY=$(grep SECRET f) run",
            "KEY=`grep SECRET f` run",
            "KEY=(a SECRET b) run",
            "KEY=${A:-x SECRET y} run",
            "KEY=a\\ b/SECRET run",
            "bash -lc \"KEY=a\\ SECRET run\"",
            "bash -lc \"KEY=a\\\nSECRET run\"",
            "KEY=a\u{3000}SECRET run",
            "KEY='it'\\''s SECRET words' run",
            "bash -lc 'A=\"'\\''$B'\\''\" KEY=\"my SECRET words\" run'",
            "KEY=<(cat SECRET f) run",
            "KEY=1 >a/SECRET run",
            // The command after a glued separator, whose name is not seen.
            "KEY=1;echo SECRET",
            "KEY=1&&echo SECRET",
            "run -q|grep SECRET",
            "#a/SECRET words\nrun",
            "a/-pSECRET",
            "echo SECRET",
            "printf SECRET",
            "/usr/bin/grep -rn SECRET src",
            "egrep SECRET f",
            "fgrep SECRET f",
            "rg SECRET",
            "sed s/SECRET/x/ f",
            "awk SECRET f",
            "perl -pe s/SECRET/x/ f",
            "jq .SECRET f",
            "curl x.example/SECRET",
            "wget x.example/SECRET",
        ] {
            let kept = signature_of(cmd);
            assert!(!kept.0.contains("SECRET") && !kept.1.contains("SECRET"), "{cmd}: {kept:?}");
            assert_eq!(restated(&kept.0, &kept.1), kept, "it would be rewritten at every start");
        }
    }

    #[test]
    fn a_pair_of_an_earlier_version_comes_under_the_same_rule() {
        for (exe, cmd, kept) in [
            ("git", "git add", ("git", "git add")),
            ("ls;", "ls; echo", ("unknown", "unknown")),
            ("cat", "cat /a/b;", ("cat", "cat /a/b")),
            ("python3", "python3 import os\nprint(1)", ("python3", "python3")),
            ("grep", "grep SECRET", ("grep", "grep")),
            // `export KEY=$(grep SECRET f)`
            ("export", "export SECRET", ("export", "export")),
            // `KEY=ab/SECRET== python3 x.py`
            ("python3", "SECRET== python3", ("python3", "python3")),
            // `key=SECRET; ls`, `key=ab/SECRET; ls`, `KEY=$(grep SECRET f)`
            ("key=SECRET;", "key=SECRET; ls", ("unknown", "unknown")),
            ("SECRET;", "SECRET; ls", ("unknown", "unknown")),
            ("SECRET", "KEY=$(grep SECRET", ("unknown", "unknown")),
            ("unknown", "unknown", ("unknown", "unknown")),
        ] {
            let now = restated(exe, cmd);
            assert_eq!((now.0.as_str(), now.1.as_str()), kept, "{cmd}");
            assert_eq!(restated(&now.0, &now.1), now, "it would be rewritten at every start");
        }
    }
}
