//! Line coverage of the shipped Lua files. Counts lines as they run with a line
//! hook, and takes the lines that could run from the compiled chunk, because
//! blank lines, comments and `end`s never do.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use mlua::{HookTriggers, Lua, VmState};

use super::expect;

type Lines = Rc<RefCell<BTreeSet<usize>>>;

/// Collects the lines of chunk `name` that run in `lua` into `lines`.
pub fn record(lua: &Lua, name: &'static str, lines: &Lines) {
    let lines = lines.clone();
    expect(lua.set_hook(HookTriggers::EVERY_LINE, move |_, debug| {
        if debug.source().source.as_deref() == Some(name)
            && let Some(line) = debug.current_line()
        {
            lines.borrow_mut().insert(line);
        }
        Ok(VmState::Continue)
    }));
}

/// Every line of `source` that has code on it.
pub fn executable_lines(source: &str) -> BTreeSet<usize> {
    let lua = Lua::new();
    let chunk = expect(lua.load(source).into_function());
    let bytecode = chunk.dump(false);
    let mut reader = Reader {
        // Behind the 12 byte header, which describes the machine we run on.
        bytes: &bytecode[12..],
        lines: BTreeSet::new(),
    };
    reader.function();
    reader.lines
}

/// Walks a Lua 5.1 binary chunk, see `ldump.c`.
struct Reader<'a> {
    bytes: &'a [u8],
    lines: BTreeSet<usize>,
}

impl Reader<'_> {
    fn skip(&mut self, count: usize) {
        self.bytes = &self.bytes[count..];
    }

    fn int(&mut self) -> usize {
        let (int, rest) = self.bytes.split_at(size_of::<i32>());
        self.bytes = rest;
        i32::from_ne_bytes(expect(int.try_into())) as usize
    }

    fn string(&mut self) {
        let (length, rest) = self.bytes.split_at(size_of::<usize>());
        self.bytes = rest;
        self.skip(usize::from_ne_bytes(expect(length.try_into())));
    }

    fn function(&mut self) {
        self.string(); // source
        self.int(); // first line
        self.int(); // last line
        self.skip(4); // upvalues, parameters, varargs, stack
        let instructions = self.int();
        self.skip(4 * instructions);
        for _ in 0..self.int() {
            let kind = self.bytes[0];
            self.skip(1);
            match kind {
                0 => {}
                1 => self.skip(1),
                3 => self.skip(size_of::<f64>()),
                4 => self.string(),
                other => panic!("unknown constant type {other}"),
            }
        }
        for _ in 0..self.int() {
            self.function();
        }
        for _ in 0..self.int() {
            let line = self.int();
            self.lines.insert(line);
        }
        for _ in 0..self.int() {
            self.string();
            self.skip(2 * size_of::<i32>()); // where a local is visible
        }
        for _ in 0..self.int() {
            self.string(); // upvalue name
        }
    }
}

/// Writes one line of the report, past the test harness's capture so that it
/// shows for passing tests, and returns the share of lines covered.
pub fn report(name: &str, source: &str, lines: &Lines) -> f64 {
    use std::io::Write;

    let executable = executable_lines(source);
    let hit = lines.borrow();
    let missed: Vec<_> = executable.difference(&hit).collect();
    let covered = executable.len() - missed.len();
    let share = covered as f64 / executable.len() as f64;
    expect(writeln!(
        std::io::stderr(),
        "Lua coverage: {name} {covered}/{} lines ({:.1}%), missed {missed:?}",
        executable.len(),
        100.0 * share
    ));
    share
}
