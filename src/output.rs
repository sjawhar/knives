//! Command output that a confirming recording pass can hold until it knows
//! whether its checks agree. With no hold, each line prints immediately.

use std::cell::RefCell;

/// Which process stream receives a line.
#[derive(Debug, Clone, Copy)]
pub enum Stream {
    Out,
    Err,
}

/// One complete print call, including any embedded line breaks.
#[derive(Debug)]
pub struct Line {
    pub stream: Stream,
    pub text: String,
}

thread_local! {
    /// Nested holds belong to this command's thread, never another writer.
    static HOLDS: RefCell<Vec<Vec<Line>>> = const { RefCell::new(Vec::new()) };
    /// Whether a [`HumanToStderr`] guard sends this thread's stdout lines to
    /// stderr.
    static HUMAN_TO_STDERR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Print a line, or save it in the innermost active hold. A stdout line goes
/// to stderr while a [`HumanToStderr`] guard lives.
pub fn say(stream: Stream, text: String) {
    let stream = match stream {
        Stream::Out if HUMAN_TO_STDERR.get() => Stream::Err,
        stream => stream,
    };
    let line = Line { stream, text };
    HOLDS.with_borrow_mut(|holds| {
        if let Some(held) = holds.last_mut() {
            held.push(line);
        } else {
            match line.stream {
                Stream::Out => println!("{}", line.text),
                Stream::Err => eprintln!("{}", line.text),
            }
        }
    });
}

/// While it lives, every line [`say`] would print on stdout goes to stderr:
/// for a command whose stdout holds one machine-readable object, which it
/// prints itself, past [`say`] ([`human_to_stderr`]).
#[must_use]
#[derive(Debug)]
pub struct HumanToStderr {
    /// Whether stdout lines went to stderr before this guard, which its drop
    /// restores.
    before: bool,
}

/// Send this thread's stdout lines to stderr until the guard drops.
pub fn human_to_stderr() -> HumanToStderr {
    HumanToStderr {
        before: HUMAN_TO_STDERR.replace(true),
    }
}

impl Drop for HumanToStderr {
    fn drop(&mut self) {
        HUMAN_TO_STDERR.set(self.before);
    }
}

/// A scoped output hold. Unconsumed lines are emitted on drop, so an error
/// does not silently discard the checks that explain it. Holds finish inside-out.
#[must_use]
#[derive(Debug)]
pub struct Hold {
    depth: usize,
    active: bool,
}

/// Start a nested hold on this thread.
pub fn hold() -> Hold {
    let depth = HOLDS.with_borrow_mut(|holds| {
        holds.push(Vec::new());
        holds.len()
    });
    Hold {
        depth,
        active: true,
    }
}

impl Hold {
    /// Remove this hold and return its lines without printing them.
    pub fn take(mut self) -> Vec<Line> {
        self.active = false;
        self.remove()
    }

    /// Remove this hold and discard its lines.
    pub fn discard(self) {
        drop(self.take());
    }

    /// Pop this scope, preserving the nesting invariant.
    fn remove(&self) -> Vec<Line> {
        HOLDS.with_borrow_mut(|holds| {
            assert_eq!(
                holds.len(),
                self.depth,
                "output holds must finish inside-out"
            );
            holds.pop().unwrap_or_default()
        })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if self.active {
            emit(self.remove());
        }
    }
}

/// Emit saved lines through any enclosing hold, preserving stream and order.
pub fn emit(lines: Vec<Line>) {
    for line in lines {
        say(line.stream, line.text);
    }
}

/// Print one stdout line, respecting this thread's output holds.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::output::say($crate::output::Stream::Out, format!($($arg)*)) };
}

/// Print one stderr line, respecting this thread's output holds.
#[macro_export]
macro_rules! say_err {
    ($($arg:tt)*) => { $crate::output::say($crate::output::Stream::Err, format!($($arg)*)) };
}
