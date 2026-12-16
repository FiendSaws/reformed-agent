// Cases from upstream hermes-agent's test_hardline_wrappers_attached.py,
// test_approval_carriers.py and test_approval_quoted_words.py.

fn assert_hardline(commands: &[&str]) {
    for command in commands {
        assert!(
            hardline_reason(command, false).is_some(),
            "expected a hardline block for {command:?}"
        );
    }
}

fn assert_no_hardline(commands: &[&str]) {
    for command in commands {
        assert_eq!(
            hardline_reason(command, false),
            None,
            "expected no hardline block for {command:?}"
        );
    }
}

#[test]
fn hardline_reads_the_program_behind_prlimit_flock_unbuffer_and_screen() {
    assert_hardline(&[
        "prlimit --nproc=64 shutdown now",
        "prlimit --output RESOURCE shutdown now",
        "prlimit -o RESOURCE shutdown now",
        "flock /tmp/hermes.lock shutdown now",
        "flock -- /tmp/hermes.lock shutdown now",
        "flock -n -- /tmp/hermes.lock shutdown now",
        "flock -w 5 /tmp/hermes.lock reboot",
        "unbuffer shutdown now",
        "screen shutdown now",
        "screen -dmS job reboot",
        "sudo -u alice shutdown now",
        "nohup flock /tmp/hermes.lock reboot",
        "env FOO=1 flock /tmp/hermes.lock reboot",
        "ls; unbuffer poweroff",
    ]);
    assert_eq!(
        check_approval("flock /tmp/hermes.lock reboot"),
        ApprovalDecision::Denied
    );
}

#[test]
fn wrapper_lookups_reattaches_and_lock_files_are_not_programs() {
    assert_no_hardline(&[
        "flock /tmp/hermes.lock python backup.py",
        "screen -r reboot",
        "screen -x reboot",
        "screen -list reboot",
        "screen -ls reboot",
        "screen -wipe reboot",
        "screen -dls reboot",
        "flock -- reboot ls",
        "flock -n -- reboot ls",
        "prlimit -o reboot ls",
        "env --split-string='echo reboot'",
        "flock /tmp/hermes.lock",
        "screen",
    ]);
}

#[test]
fn hardline_reads_the_code_a_shell_runs_with_c() {
    assert_hardline(&[
        "sh -c 'reboot'",
        "bash -c 'shutdown -h now'",
        "dash -c 'reboot'",
        "zsh -c 'reboot'",
        "ksh -c 'reboot'",
        "/bin/sh -c 'reboot'",
        "sh -c 'systemctl poweroff'",
        "sh -c -x 'reboot'",
        "bash -c -e 'reboot'",
        "sh -ce -- 'reboot'",
        "bash -c -o nounset 'reboot'",
        "bash --rcfile /tmp/rc -c 'reboot'",
        "bash +c 'reboot'",
        "bash +xc 'reboot'",
        "sh -cx 'reboot'",
        "sh -lc 'reboot'",
        "sh -c 'sh -c reboot'",
        "ls; sh -c 'reboot'",
        "sudo -u root sh -c 'reboot'",
        "env FOO=1 sh -c 'reboot'",
        "flock /tmp/hermes.lock sh -c 'reboot'",
    ]);
}

#[test]
fn shell_c_data_and_ended_options_are_not_code() {
    assert_no_hardline(&[
        "sh -c 'echo reboot'",
        "bash -c 'git commit -m reboot'",
        "sh -c 'systemctl status nginx'",
        "sh -cx 'echo reboot'",
        "sh -- -c reboot",
        "sh /dev/null -c reboot",
        "bash -lc 'ls -la'",
        "sudo -u root sh",
        "python3 -c 'import os; os.system(\"reboot\")'",
    ]);
}

#[test]
fn shell_code_nested_past_the_depth_limit_fails_closed() {
    let nested = |code: &str, levels: usize| {
        (0..levels).fold(code.to_string(), |inner, _| {
            format!("sh -c '{}'", inner.replace('\'', r"'\''"))
        })
    };
    assert_eq!(hardline_reason(&nested("echo hi", 4), false), None);
    assert!(hardline_reason(&nested("reboot", 4), false).is_some());
    assert_eq!(
        hardline_reason(&nested("echo hi", 5), false),
        Some("shell code nested too deep to check")
    );
    // A raw match keeps its own reason.
    assert_eq!(
        hardline_reason(&format!("{}; reboot", nested("echo hi", 5)), false),
        Some("host shutdown/reboot/halt")
    );
}

#[test]
fn lexer_nesting_past_its_limit_fails_closed() {
    let parens = format!("{}true{}; rm '-rf' /", "( ".repeat(65), " )".repeat(65));
    let braces = format!("echo {}x{}; rm '-rf' /", "${a:-".repeat(65), "}".repeat(65));
    for command in [parens, braces] {
        assert_eq!(
            hardline_reason(&command, false),
            Some("shell code too nested or ambiguous to check"),
            "{command:?}"
        );
    }
}

#[test]
fn opaque_readings_that_may_hide_a_command_fail_closed() {
    for command in [
        "cat <<$X\n$X\nreboot",
        "cat <<`X`\n`X`\nr''eboot",
        "cat <<EOF $(\nr''eboot\n)\nhi\nEOF",
        "echo \"${a:-'$(r''eboot)'}\"",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("shell code too nested or ambiguous to check"),
            "{command:?}"
        );
    }
    // The raw text already reads a bare verb after a backtick.
    assert_eq!(
        hardline_reason("cat <<`X`\n`X`\nreboot", false),
        Some("host shutdown/reboot/halt")
    );
    assert_no_hardline(&["echo \"${a:-'x'}\"", "cat <<EOF\nhi\nEOF"]);
}

#[test]
fn arithmetic_that_bash_reads_as_subshells_is_read() {
    assert_hardline(&["((reboot) )", "((rm '-rf' /) )", "echo $((reboot) )"]);
    assert_no_hardline(&["echo $((1 << 2))", "(( x = 1 << 2 ))"]);
}

#[test]
fn ansi_c_quotes_are_read_decoded() {
    assert_hardline(&[
        r"bash -c $'echo hi\nreboot'",
        r"$'\x72eboot'",
        r"rm $'-r\x66' /",
        r"rm $'\x2drf' /",
        r"kill -9 $'\x2d1'",
        r"$'\x72\145b\U0000006fot'",
        r"$'reboot\0x'",
    ]);
    assert_no_hardline(&[
        r"cut -d$'\t' -f2 a.tsv",
        r"sort -t$'\t' -k2",
        r"column -ts$'\t'",
        r"git log --pretty=format:$'%h\t%s'",
        r"bash -c $'cd x\nmake'",
        r"printf $'a\tb\n'",
        "bash -c $'echo hi'",
    ]);
    // Escapes bash keeps as written: unknown, a surrogate, no digits, `\c`
    // last and a backslash at the end of the input.
    let lines = |command: &str| pipe_shell::command_lines::command_lines(command).unwrap().lines;
    assert_eq!(
        lines(r"bash -c $'echo \q\ud800\x\cA\c'"),
        [r"bash -c $'echo \q\ud800\x\cA\c'", "echo \\q\\ud800\\x\u{1}\\c"]
    );
    assert_eq!(lines("echo $'a\\"), ["echo $'a\\"]);
}

#[test]
fn a_delimiter_joined_by_a_backslash_newline_fails_closed() {
    assert_eq!(
        hardline_reason("cat <<EOF\nEO\\\nF\nreboot", false),
        Some("shell code too nested or ambiguous to check")
    );
}

#[test]
fn ansi_c_codes_bash_writes_as_nothing_are_dropped() {
    assert_hardline(&[r"re$'\U80000000'boot", r"re$'\UFFFFFFFF'boot"]);
}

#[test]
fn ansi_c_control_backslash_takes_both_backslashes() {
    assert_hardline(&[
        r"bash -c $'true\c\\\nreboot'",
        r"bash -c $'true\c\\\x3breboot'",
    ]);
}

#[test]
fn a_verb_ends_at_any_character_outside_a_name() {
    assert_hardline(&[
        "echo hi\nreboot$x",
        "if :; then reboot$(:); fi",
        "true | reboot{,}",
    ]);
}

#[test]
fn fish_bundles_attached_values_and_abbreviations_are_code() {
    assert_hardline(&[
        "fish -lc reboot",
        "fish -ic reboot",
        "fish -creboot",
        "fish -Creboot",
        "fish --comm reboot",
        "fish --comm=reboot",
        "fish --init reboot",
    ]);
    assert_no_hardline(&["fish -l", "fish -l script.fish", "fish --login"]);
}

#[test]
fn a_script_named_after_a_verb_is_not_the_verb() {
    assert_no_hardline(&[
        "./bin/shutdown.sh",
        "scripts/reboot-vm.sh",
        "cd app && scripts/reboot-vm.sh",
        "tools/halt-workers",
    ]);
    // The raw text still blocks what it blocked before.
    assert_hardline(&["shutdown.sh", "reboot-now", "/sbin/reboot.exe"]);
}

#[test]
fn coproc_names_env_dash_and_fish_code_are_read() {
    assert_hardline(&[
        "coproc NAME { reboot; }",
        "env - reboot",
        "fish -C reboot -c true",
        "fish --command=reboot",
        "fish --init-command reboot",
    ]);
    assert_no_hardline(&["fish -c 'echo reboot'", "coproc NAME { echo hi; }"]);
}

#[test]
fn command_builtin_doas_and_eval_run_their_program() {
    assert_hardline(&[
        "command reboot",
        "builtin exec reboot",
        "doas reboot",
        "doas -u root reboot",
        "eval reboot",
    ]);
    assert_no_hardline(&["command -v reboot", "command -V reboot"]);
}

#[test]
fn shell_c_is_found_past_valued_and_foreign_option_letters() {
    assert_hardline(&[
        "bash -oo errexit nounset -c reboot",
        "zsh -Gc 'reboot'",
        "dash -Ic 'reboot'",
        "ksh -Gc 'reboot'",
        "sh -Wc reboot",
    ]);
}

#[test]
fn reserved_words_and_time_before_a_program_are_skipped() {
    assert_hardline(&[
        "if true; then reboot; fi",
        "{ reboot; }",
        "! reboot",
        "time reboot",
        "time -p reboot",
        "/usr/bin/time -o t.txt reboot",
        "coproc reboot",
        "while :; do shutdown now; done",
        "{ bash -c \"rm '-rf' /\"; }",
    ]);
}

#[test]
fn function_bodies_are_read_as_commands() {
    assert_hardline(&[
        "f() { reboot; }; f",
        "function f { reboot; }",
        "function f() { reboot; }",
        "f() ( rm '-rf' / )",
    ]);
    assert_no_hardline(&["f() { echo hi; }; f"]);
    assert_eq!(detect_dangerous_command("f() { echo hi; }; f"), None);
}

#[test]
fn opaque_text_inside_backticks_fails_closed() {
    assert_eq!(
        hardline_reason(r"echo `echo \`rm '-rf' /\``", false),
        Some("escapes inside backticks too unclear to check")
    );
    assert_no_hardline(&["echo `date`"]);
}

#[test]
fn a_program_run_by_path_matches_by_name() {
    assert_hardline(&["/sbin/reboot", "/usr/sbin/shutdown -h now"]);
}

#[test]
fn ordinary_compound_commands_are_not_blocked() {
    let commands = [
        "if [ -f x ]; then echo ok; fi",
        "time cargo build",
        "/usr/bin/env python3 x.py",
        "{ echo a; echo b; }",
        "for f in a b; do echo $f; done",
    ];
    assert_no_hardline(&commands);
    for command in commands {
        assert_eq!(detect_dangerous_command(command), None, "{command:?}");
    }
}

#[test]
fn quoted_command_and_option_words_match_as_the_shell_passes_them() {
    assert_hardline(&[
        "rm '-rf' /",
        "rm \"-rf\" /",
        "rm $'-rf' /",
        "sudo rm '-r'f /",
        "rm \\\n'-rf' /",
        "kill -9 '-1'",
        "k'ill' -9 '-1'",
        "'shutdown' now",
        "echo `kill -9 '-1'`",
        "echo $(rm '-rf' /)",
        "echo \"$((1 << 2))\"; kill -9 '-1'",
        "echo $((1 << 2)); kill -9 '-1'",
        "cat <<'EOF' > /tmp/n.md\nit's data\nEOF\nrm '-rf' /",
    ]);
    for command in [
        "git reset '--hard'",
        "git reset --'hard'",
        "'git' reset '--hard'",
        "git clean \"-fdx\"",
        "chmod '-R' 777 /tmp/x",
        "kill '-9' 1234",
        "find /tmp/x '-exec' rm {} +",
        "find /tmp/x -name 'a;b' '-exec' rm {} +",
    ] {
        assert!(
            detect_dangerous_command(command).is_some(),
            "expected approval for {command:?}"
        );
    }
}

#[test]
fn quoted_data_keeps_its_quotes() {
    let data = [
        "find /tmp/x -name '-del*'",
        "rm \"-r\\f\" /tmp/x",
        "rm '-rf /tmp/x'",
        "find /tmp/x -name 'rm' -print",
        "git log --grep 'rm' --reverse",
        "echo 'rm' -rf",
        "ls 'rm' -lr",
        "grep -F '/usr/bin/rm' -r .",
        "echo -exec 'rm' -rf",
        "echo done > '-1'",
        "find /tmp/x > '-exec' rm",
    ];
    assert_no_hardline(&data);
    for command in data {
        assert_eq!(detect_dangerous_command(command), None, "{command:?}");
    }
    // Here-document bodies and their terminator lines are not the command's
    // words (the raw text still asks for `kill -9`).
    assert_no_hardline(&[
        "cat <<'EOF'\nkill -9 '-1'\nEOF",
        "echo \"$(cat <<'EOF'\nkill -9 '-1'\nEOF\n)\"",
        "cat <<\"kill -9 '-1'\"\nnotes\nkill -9 '-1'",
    ]);
    // An unquoted body line ending in `\` may join the delimiter: refused.
    assert_hardline(&["cat <<EOF\nx\\\nEOF\nkill -9 '-1'\nEOF"]);
}

#[test]
fn globs_and_braces_that_may_name_another_command_fail_closed() {
    for command in [
        "{reboot,}",
        "re{boot,}",
        "/usr/sbin/rebo?*",
        "/sbin/re[b]oot",
        "rebo?t; ls",
        "(rebo?t)",
        "{env,reboot}",
        "env -{u,x} reboot",
        "sh {-c,reboot}",
        "bash -c 'rebo?t'",
    ] {
        assert_eq!(
            pipe_shell::command_lines::command_lines(command).unwrap_err(),
            "a glob or brace may expand into another command",
            "{command:?}"
        );
    }
    // Words after a program, in a `case` pattern or in an array are data.
    assert_no_hardline(&[
        "ls *.rs {a,b}",
        "FILES=*.rs cargo test",
        "[ -f x ] && [[ -f y ]]",
        "case x in\n*.rs) echo rs;;\na*|b?) echo ab;;\nesac",
        "files=(*.rs\n[ab]*)",
        "echo $(( a[1] * 2 ))",
    ]);
}

#[test]
fn fish_keywords_and_zsh_modifiers_before_a_program_are_skipped() {
    assert_hardline(&[
        "true; and reboot",
        "false; or reboot",
        "not reboot",
        "begin reboot; end",
        "noglob reboot",
        "nocorrect reboot",
        "- reboot",
        "repeat 3 reboot",
    ]);
}

#[test]
fn sudo_permission_listings_are_distinguished_from_power_commands() {
    assert_no_hardline(&[
        "sudo -n -l /usr/bin/systemctl reboot",
        "sudo -n -l systemctl reboot",
        "hostname; sudo -n -l /usr/bin/systemctl reboot; date",
        "sudo --non-interactive --list /sbin/init 6",
        "sudo --list /sbin/poweroff",
        "sudo --list poweroff",
        "sudo -ll shutdown",
        "sudo -nl halt",
        "sudo -ln reboot",
        "sudo -l -- /sbin/telinit 0",
        "sudo -l -- telinit 0",
        "sudo -l su -c reboot",
        "sudo -ll su -c reboot",
        "sudo -u root -l reboot",
    ]);
    assert_hardline(&[
        "sudo -l /usr/bin/systemctl reboot; sudo -n /usr/bin/systemctl poweroff",
        "sudo -l systemctl reboot; sudo -n systemctl poweroff",
        "sudo -l reboot\nreboot",
        "sudo -n -- /usr/bin/systemctl reboot",
        "sudo -ul /usr/bin/systemctl reboot",
        "sudo -p -l reboot",
        "sudo -l echo $(reboot)",
        "sudo -k /sbin/poweroff",
        "sudo -l reboot && reboot",
        "sudo -l reboot || poweroff",
        "sudo -l reboot | reboot",
        "sudo -u root reboot",
        "systemctl kexec",
    ]);
}
