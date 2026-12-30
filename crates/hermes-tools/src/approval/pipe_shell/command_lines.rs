// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The simple commands a command runs, one line each, for the hardline and
//! dangerous-command patterns (upstream hermes-agent's wrapper peel, shell
//! `-c` carrier scan and quoted-word pass). It shares the pipe-to-shell
//! lexer, so a word, a quote or a command's end reads the same in both.
//!
//! The patterns still read the raw command; these lines only add matches. A
//! line holds a command's words without its redirections. A quoted word loses
//! its quotes only where the shell passes a command or option word of plain
//! characters (`rm '-rf' /`, `k'ill' -9 '-1'`, `$'\x2drf'` decoded), so data
//! such as `-name 'rm'` or `'-rf /'` keeps them; a program also loses its
//! directory (`/sbin/reboot`). Here-document bodies are not words. Reserved
//! words (`then`, `{`, `!`) and wrappers (`flock x.lock reboot`) before a
//! program give a second line from the program on, for the patterns anchored
//! at a command's start, and a shell's `-c` code (fish's `-C` and
//! `--command` too) is read as a command of its own.
//!
//! Other text the lexer marks opaque keeps its lines, as a misread can only
//! block more; text these lines cannot hold is refused: nesting deeper than
//! the lexer or carrier limits, an opaque reading that may hide a command
//! (a here-document's delimiter or body misplaced, quotes in `"${...}"`),
//! opaque text inside backticks (where bash removes a level of escapes first)
//! and a glob or brace the shell may expand into another program or option
//! (`re{boot,}`, `/sbin/rebo?t`), outside a `case` pattern or an array. Behind
//! `timeout`, `nice`, `stdbuf` or `ionice` and in a here-document, such text
//! asks instead (`Reader::asks_unread`) and the rest is still read.
//!
//! Some text is read but its lines may miss a command, so `Lines::ask` names
//! why a person must decide, and the command is not blocked: an expansion in
//! the program, a wrapper's words or a shell's arguments (`"$cmd"`,
//! `$(echo reboot)`, `env -$opts`, `sh -c "$cmd"`), whose text is not known
//! until it runs, and zsh's `-c` code, as its short forms (`for i (1) cmd`,
//! `if [[ c ]] cmd`, `while c { cmd }`) are not modelled. Hardline patterns
//! still match the lines that are read.
//!
//! A here-document that a shell reads as its commands is read as code too.
//!
//! Out of scope: wrappers outside `WRAPPERS` (`xargs`), `su -c` and code that
//! reaches a shell another way (`sh <<< code`, `cat <<EOF | sh`, `{ sh; } <<EOF`),
//! which other checks ask about.

mod env_split;
mod render;
mod wrappers;

use std::collections::{BTreeSet, HashSet};

use super::lexer::{complete_tokens, Frame, Op, Token, Word};
use super::{CommandName, MAX_CARRIER_DEPTH, PIPE_SHELL_NAMES};
pub(in crate::approval) use render::git_subcommand_at;
use render::{dequoted, line};
pub(in crate::approval) use wrappers::shell_code;
use wrappers::{
    first_non_reserved, fish_code, is_value_wrapper, may_name_command, program, ProgramResult,
};

const TOO_DEEP: &str = "shell code nested too deep to check";
const UNREADABLE: &str = "shell code too nested or ambiguous to check";
const BACKTICKS: &str = "escapes inside backticks too unclear to check";
const EXPANDED: &str = "a glob or brace may expand into another command";
const COMPUTED: &str = "an expansion may name another command";
const ZSH: &str = "zsh code may run commands in forms too unclear to check";

/// How names in `/dev/` that are not disks start.
const DISKLESS_DEV: &[&str] = &[
    "shm/", "tcp/", "udp/", "fd/", "pts/", "tty", "cu.", "serial/",
];

/// Whether `raw` starts with an expansion, whose text its value lacks.
fn starts_with_expansion(raw: &str) -> bool {
    let raw = raw.trim_start_matches(['"', '\'']);
    raw.starts_with('`') || (raw.starts_with('$') && !raw[1..].starts_with(['"', '\'']))
}

/// Whether `target`, which holds an expansion or a glob, may name a disk.
fn may_name_disk(target: &str) -> bool {
    target
        .strip_prefix("/dev/")
        .is_some_and(|name| !DISKLESS_DEV.iter().any(|start| name.starts_with(start)))
}

/// One simple command being read in a frame.
#[derive(Default)]
struct Simple<'t> {
    words: Vec<&'t Word>,
    /// The next word is a redirection's target (`Some(true)` for output
    /// redirections whose decoded target is checked), a here-document's
    /// delimiter or a here-string's text (`Some(false)`).
    redirect: Option<bool>,
    /// The frame it is read in; `None` at the top.
    frame: Option<Frame>,
    /// The frame is an array's elements (`a=(*.txt)`), which do not run.
    array: bool,
    /// The frame is true arithmetic (not a subshell fallback), whose words do
    /// not run.
    arith: bool,
    /// The frame is a parenthesised `case` pattern (`case x in (a)`), whose
    /// words do not run.
    case_pattern: bool,
    /// Open `case` constructs in this frame.
    case_depth: usize,
    /// Next `(` in this frame opens a parenthesised `case` pattern (after
    /// `case ... in\n` or `;;` / `;&` / `;;&`).
    expect_case_pat: bool,
    /// `Op::HereDoc` operator offsets attached to this simple command.
    heredoc_ops: Vec<usize>,
}

/// Whether the operator first in `tokens` ends a `case` pattern: a `)`,
/// perhaps after more `|` alternatives.
fn ends_pattern(text: &str, tokens: &[Token]) -> bool {
    tokens
        .chunks(2)
        .find_map(|pair| match pair {
            [Token::Op { op: Op::Pipe, .. }, Token::Word(_)] => None,
            [Token::Op {
                op: Op::Terminator,
                at,
            }, ..] => Some(text[*at..].starts_with(')')),
            _ => Some(false),
        })
        .unwrap_or(false)
}

/// Index of the `Token::Close` matching the `Token::Open` at `open_at`.
fn matching_close(tokens: &[Token], open_at: usize) -> Option<usize> {
    let mut depth = 0usize;
    tokens[open_at..]
        .iter()
        .enumerate()
        .find_map(|(offset, token)| {
            match token {
                Token::Open { .. } => depth += 1,
                Token::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open_at + offset);
                    }
                }
                _ => {}
            }
            None
        })
}

/// Whether an `Open { arith: true }` at `open_at` stays true arithmetic rather
/// than falling back to subshells (which the lexer marks with `Token::Opaque`
/// immediately after the inner `Token::Close`).
fn is_true_arith(tokens: &[Token], open_at: usize, parent_arith: bool) -> bool {
    let own_ok = |at| {
        matching_close(tokens, at)
            .is_some_and(|close| !matches!(tokens.get(close + 1), Some(Token::Opaque)))
    };
    let is_double = matches!(
        tokens.get(open_at + 1),
        Some(Token::Open {
            frame: Frame::Subshell,
            arith: true,
            ..
        })
    );
    if is_double {
        own_ok(open_at) && own_ok(open_at + 1)
    } else {
        parent_arith && own_ok(open_at)
    }
}

/// Whether the `Op::Redirect` at `at` can write to its target file.
fn is_output_redirect(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    let after_fd = if let Some(after) = rest.strip_prefix('{') {
        after.split_once('}').map_or(rest, |(_, tail)| tail)
    } else {
        rest.trim_start_matches(|c: char| c.is_ascii_digit())
    };
    after_fd.starts_with(['>', '&']) || after_fd.starts_with("<>")
}

/// Whether any word holds an unquoted glob or brace.
fn expands(words: &[&Word]) -> bool {
    words.iter().any(|word| word.pattern)
}

fn starts_keyword(words: &[&Word], keyword: &str) -> bool {
    first_non_reserved(words).is_some_and(|word| !word.quoted && word.value == keyword)
}

/// One word of a simple command.
#[derive(Debug)]
pub(in crate::approval) struct Arg {
    /// The word without its quotes, or as written when it is `computed`.
    pub text: String,
    /// Holds an expansion.
    pub computed: bool,
    /// Starts with an unquoted `~`.
    pub tilde: bool,
    /// Holds an unquoted glob or brace.
    pub glob: bool,
}

impl Arg {
    fn new(text: &str, word: &Word) -> Self {
        let raw = &text[word.start..word.end];
        let text = if word.computed {
            raw
        } else {
            word.value.as_str()
        };
        Self {
            text: text.to_string(),
            computed: word.computed,
            tilde: raw.starts_with('~'),
            glob: word.pattern,
        }
    }
}

/// What `command_lines` read: each simple command, one line each, and the
/// reason a person must decide when the lines may not show every command.
#[derive(Debug, Default)]
pub(in crate::approval) struct Lines {
    pub lines: Vec<String>,
    /// Which `lines` are output targets that start with an expansion
    /// (`>"$dir/etc/x"`, read as `>/etc/x`), so their paths are not complete.
    pub partial: Vec<usize>,
    /// The words of each simple command, from its program on.
    pub commands: Vec<Vec<Arg>>,
    /// Which `lines` a shell reads from a here-document.
    pub heredoc: HashSet<usize>,
    pub ask: Option<&'static str>,
}

/// Each simple command `command` runs, one line each, or the reason it
/// cannot be read.
pub(in crate::approval) fn command_lines(command: &str) -> Result<Lines, &'static str> {
    let mut out = Lines::default();
    read(command, 0, false, false, &mut out)?;
    Ok(out)
}

fn read(
    text: &str,
    depth: usize,
    fish: bool,
    asks_unread: bool,
    out: &mut Lines,
) -> Result<(), &'static str> {
    let tokens = complete_tokens(text, fish).ok_or(UNREADABLE)?;
    let mut reader = Reader {
        text,
        tokens: &tokens,
        depth,
        fish,
        asks_unread,
        out,
        shell_heredocs: Vec::new(),
    };
    let mut current = Simple::default();
    let mut outer = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Word(word) => reader.handle_word(word, &mut current),
            Token::Op { op, at } => reader.handle_op(index, *op, *at, &mut current)?,
            Token::Open { frame, arith, at } => {
                let open = FrameOpen {
                    frame: *frame,
                    arith: *arith,
                    at: *at,
                };
                let next = reader.open_frame(index, open, &mut current);
                outer.push(std::mem::replace(&mut current, next));
            }
            Token::Close => {
                let inner = std::mem::replace(&mut current, outer.pop().unwrap_or_default());
                reader.close_frame(&mut current, &inner)?;
            }
            Token::Opaque if in_backtick(&current, &outer) => reader.unread(BACKTICKS)?,
            Token::Body {
                start,
                end,
                computed,
                operator,
            } => {
                if let Some(&(_, is_fish)) = reader
                    .shell_heredocs
                    .iter()
                    .find(|&&(op_at, _)| op_at == *operator)
                {
                    if *computed {
                        reader.out.ask.get_or_insert(COMPUTED);
                    }
                    let asks_unread = std::mem::replace(&mut reader.asks_unread, true);
                    let first = reader.out.lines.len();
                    reader.read_carrier(&text[*start..*end], is_fish)?;
                    reader.out.heredoc.extend(first..reader.out.lines.len());
                    reader.asks_unread = asks_unread;
                }
            }
            Token::Opaque => {}
        }
    }
    // A here-document's body follows a newline, so none is open here.
    reader.add_command(&current.words, &[], false)
}

fn in_backtick(current: &Simple<'_>, outer: &[Simple<'_>]) -> bool {
    std::iter::once(current)
        .chain(outer)
        .any(|simple| simple.frame == Some(Frame::Backtick))
}

struct FrameOpen {
    frame: Frame,
    arith: bool,
    at: usize,
}

struct Reader<'a> {
    text: &'a str,
    tokens: &'a [Token],
    depth: usize,
    fish: bool,
    /// Text that cannot be read asks instead of being refused.
    asks_unread: bool,
    out: &'a mut Lines,
    /// `(heredoc_operator_offset, is_fish)` for here-documents fed to a shell command.
    shell_heredocs: Vec<(usize, bool)>,
}

impl Reader<'_> {
    /// Refuses text that cannot be read for `reason`, or asks about it.
    fn unread(&mut self, reason: &'static str) -> Result<(), &'static str> {
        if !self.asks_unread {
            return Err(reason);
        }
        self.out.ask.get_or_insert(reason);
        Ok(())
    }

    fn read_carrier(&mut self, code: &str, fish: bool) -> Result<(), &'static str> {
        if self.depth == MAX_CARRIER_DEPTH {
            return self.unread(TOO_DEEP);
        }
        read(code, self.depth + 1, fish, self.asks_unread, self.out)
            .or_else(|reason| self.unread(reason))
    }

    fn handle_word<'t>(&mut self, word: &'t Word, current: &mut Simple<'t>) {
        match current.redirect.take() {
            Some(true) => {
                let raw = &self.text[word.start..word.end];
                let partial = word.computed && starts_with_expansion(raw);
                if !partial && (word.computed || word.pattern) && may_name_disk(&word.value) {
                    self.out.ask.get_or_insert(COMPUTED);
                }
                if word.value.contains(['/', '.']) {
                    if partial {
                        self.out.partial.push(self.out.lines.len());
                    }
                    self.out.lines.push(format!(">{}", word.value));
                }
            }
            Some(false) => {}
            None => {
                if !word.quoted
                    && word.value == "esac"
                    && current.case_depth > 0
                    && first_non_reserved(&current.words).is_none()
                {
                    current.case_depth -= 1;
                    current.expect_case_pat = false;
                }
                current.words.push(word);
            }
        }
    }

    fn handle_op(
        &mut self,
        index: usize,
        op: Op,
        at: usize,
        current: &mut Simple<'_>,
    ) -> Result<(), &'static str> {
        if !matches!(op, Op::Pipe | Op::Terminator) {
            if op == Op::HereDoc {
                current.heredoc_ops.push(at);
            }
            current.redirect = Some(op == Op::Redirect && is_output_redirect(self.text, at));
            return Ok(());
        }
        current.redirect = None;
        let words = std::mem::take(&mut current.words);
        let heredocs = std::mem::take(&mut current.heredoc_ops);
        let pat_end = ends_pattern(self.text, &self.tokens[index..]);
        if !self.fish {
            if starts_keyword(&words, "case") {
                current.case_depth += 1;
                current.expect_case_pat = !pat_end && op == Op::Terminator;
            } else if op == Op::Terminator
                && current.case_depth > 0
                && (self.text[at..].starts_with(";;") || self.text[at..].starts_with(";&"))
            {
                current.expect_case_pat = true;
            } else if !words.is_empty() || pat_end {
                current.expect_case_pat = false;
            }
        }
        let data = current.array || current.arith || current.case_pattern || pat_end;
        self.add_command(&words, &heredocs, data)
    }

    fn open_frame<'t>(
        &self,
        index: usize,
        open: FrameOpen,
        current: &mut Simple<'t>,
    ) -> Simple<'t> {
        let starts_case = !self.fish
            && open.frame == Frame::Subshell
            && !open.arith
            && starts_keyword(&current.words, "case");
        if starts_case {
            current.case_depth += 1;
        }
        let case_pattern = starts_case
            || (!self.fish
                && open.frame == Frame::Subshell
                && !open.arith
                && current.expect_case_pat);
        if case_pattern {
            current.expect_case_pat = false;
        }
        Simple {
            frame: Some(open.frame),
            array: !self.fish
                && open.frame == Frame::Subshell
                && self.text[..open.at].ends_with('='),
            arith: open.arith && is_true_arith(self.tokens, index, current.arith),
            case_pattern,
            ..Simple::default()
        }
    }

    fn close_frame(
        &mut self,
        current: &mut Simple<'_>,
        inner: &Simple<'_>,
    ) -> Result<(), &'static str> {
        if inner.frame == Some(Frame::Subshell)
            && (inner.words.is_empty()
                || inner.case_pattern
                || (!inner.array && starts_keyword(&current.words, "for")))
        {
            // `f()`, `case ... in (pat)` or `for ((...))`: clear the header so
            // the body starts a fresh command.
            current.words.clear();
        }
        self.add_command(
            &inner.words,
            &[],
            inner.array || inner.arith || inner.case_pattern,
        )
    }

    /// Adds one simple command's lines: its words, then its words from the
    /// program on when reserved words, wrappers or assignments come first. A
    /// shell's `-c` code, `eval`'s joined words and wrapper carriers (`env -S`,
    /// `flock -c`) are read in turn. `data`: the words are a `case` pattern, an
    /// array's elements or arithmetic, which the shell does not run.
    fn add_command(
        &mut self,
        words: &[&Word],
        heredocs: &[usize],
        data: bool,
    ) -> Result<(), &'static str> {
        if data || words.is_empty() {
            return Ok(());
        }
        let mut commands = Vec::new();
        let result = program(self.text, words, &mut commands);
        let value_wrapper = commands
            .iter()
            .copied()
            .find(|&at| is_value_wrapper(self.text, words[at]));
        if value_wrapper.is_some_and(|at| expands(&words[commands[0]..=at])) {
            self.unread(EXPANDED)?;
        }
        let asks_unread = self.asks_unread;
        self.asks_unread |= value_wrapper.is_some();
        let read = self.add_program(words, heredocs, &commands, value_wrapper, result);
        self.asks_unread = asks_unread;
        read
    }

    /// As [`Self::add_command`], from what [`program`] found in `words`.
    fn add_program(
        &mut self,
        words: &[&Word],
        heredocs: &[usize],
        commands: &[usize],
        value_wrapper: Option<usize>,
        result: Result<ProgramResult, &'static str>,
    ) -> Result<(), &'static str> {
        let result = result.or_else(|reason| {
            self.unread(reason).map(|()| ProgramResult {
                start: None,
                check_end: words.len(),
                carrier: Vec::new(),
            })
        })?;
        let end = result.check_end;
        let first = commands.first().copied().unwrap_or(end);
        if expands(&words[first..end]) {
            self.unread(EXPANDED)?;
        }
        if (first..end).any(|at| may_name_command(self.text, words, commands, at)) {
            self.out.ask.get_or_insert(COMPUTED);
        }
        let dequoted = dequoted(words, result.start);
        let as_passed = |from| line(self.text, words, from, commands, &dequoted);
        self.out.lines.push(as_passed(0));
        // The words are also read with their quotes and as arguments of a value wrapper. Its
        // value may be missing, so that the program passes for it (`timeout $T rm`), only its
        // backslashes show `.\format` to be a path, and a pattern may take a quote for the end
        // of a word (`rm -rf /home'/u'`).
        let quoted = value_wrapper.is_some() || !dequoted.is_empty();
        if let Some(at) = value_wrapper.or(result.start).filter(|_| quoted) {
            let known = &commands[..commands.partition_point(|&command| command <= at)];
            for from in BTreeSet::from([0, at]) {
                let line = line(self.text, words, from, known, &(0..0));
                self.out.lines.push(line);
            }
        }
        for code in &result.carrier {
            self.read_carrier(code, false)?;
        }
        let Some(at) = result.start else {
            return Ok(());
        };
        if at > 0 {
            self.out.lines.push(as_passed(at));
        }
        let args = words[at..].iter().map(|word| Arg::new(self.text, word));
        self.out.commands.push(args.collect());
        let word = words[at];
        let name = CommandName::new(&self.text[word.start..word.end], &word.value);
        if name.is(&["eval"]) {
            return self.scan_eval(&words[at + 1..]);
        }
        if name.is(PIPE_SHELL_NAMES) {
            return self.scan_shell(&name, &words[at + 1..], heredocs);
        }
        Ok(())
    }

    fn scan_eval(&mut self, args: &[&Word]) -> Result<(), &'static str> {
        if expands(args) {
            self.unread(EXPANDED)?;
        }
        if args.iter().any(|word| word.computed) {
            self.out.ask.get_or_insert(COMPUTED);
        }
        let code_words = match args.first() {
            Some(first) if first.value == "--" => &args[1..],
            _ => args,
        };
        let joined = code_words
            .iter()
            .map(|word| word.value.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            self.read_carrier(&joined, self.fish)?;
        }
        Ok(())
    }

    fn scan_shell(
        &mut self,
        name: &CommandName,
        args: &[&Word],
        heredocs: &[usize],
    ) -> Result<(), &'static str> {
        let is_fish = name.is(&["fish"]);
        let (codes, check_end, reads_stdin) = if is_fish {
            fish_code(args)
        } else {
            let values: Vec<&str> = args.iter().map(|word| word.value.as_str()).collect();
            let (code, check_end, reads_stdin) = shell_code(&values);
            (code.into_iter().collect(), check_end, reads_stdin)
        };
        if reads_stdin {
            for &op_at in heredocs {
                self.shell_heredocs.push((op_at, is_fish));
            }
        }
        if expands(&args[..check_end]) {
            self.unread(EXPANDED)?;
        }
        // An expansion may be the code itself (`sh -c "$cmd"`) or options that
        // carry it (`sh $opts`), whose text is not known until the shell runs. A
        // word that starts with a process substitution names a file instead
        // (`bash <(curl ...)`), which the patterns ask about.
        if args
            .iter()
            .any(|word| word.computed && !self.text[word.start..].starts_with(['<', '>']))
        {
            self.out.ask.get_or_insert(COMPUTED);
        }
        // zsh's short forms (`for i (1) cmd`, `if [[ c ]] cmd`, `while c { cmd }`)
        // run commands that this bash reading does not find.
        if name.is(&["zsh"]) && !codes.is_empty() {
            self.out.ask.get_or_insert(ZSH);
        }
        for code in codes {
            self.read_carrier(code, is_fish)?;
        }
        Ok(())
    }
}
