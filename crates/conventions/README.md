# weforge-conventions

The conventions [WeForge](https://weforge.build)'s programs share, as a Rust
library: how a program ends, what it writes where, the form of an error code,
what a signal does and how a program names its version.

The crate exists for WeForge's own programs, the `weforge` command and the
programs that run the WeForge seed. It is published because the `weforge`
command depends on it. It has not been released yet: version 0.1.0 is not on
crates.io.

## The conventions

The [conventions contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/conventions.md)
is the authority. In short:

- **Endings.** A program exits 0 when it did what was asked, 1 when it
  failed and 2 when the invocation cannot be acted on. A command that SIGINT
  or SIGTERM interrupts is ended by that signal and does not exit with 128
  plus its number.
- **Output.** stdout carries the result and nothing else. Progress,
  diagnostics and events go to stderr. Machine-readable output is compact
  JSON, one document to a line.
- **Error codes.** A code is kebab-case, and each program's codes are a
  closed list.
- **Signals.** A command stops its work, cleans up and ends by the signal
  within five seconds. A service stops and exits 0, or 1 when it failed.
- **Version.** Every program answers `--version` with its version line,
  `<program> <version> (<commit>)`, which names the commit its build came
  from.

## What the crate holds

| Item | Use |
| --- | --- |
| `Exit` | The three ordinary exits. `main` may return it. |
| `code::is_kebab` | Tests that a code has the contract's form. |
| `output` | Writers for a result, an event and a diagnostic, and `finish`, which fails a command whose result could not be written. A diagnostic's reason is made printable, and each of its lines carries the program's prefix. |
| `Stop` | Observes a stop request. A service polls it. |
| `Ending` | A command's ending policy: it ends the command by the signal that interrupted it. |
| `Version` and `version!` | A program's version and the commit its build came from. Its `Display` is the version line after the program's name. |
| `build::stamp` | Called from a program's `build.rs`: records the commit `version!` reads, from `WEFORGE_COMMIT`, the package's `.cargo_vcs_info.json` or Git, and tells Cargo when to record it again. |

The crate does not own `main` and does not parse arguments.

## Example

A command installs an `Ending` before it starts work, checks the stop request
while it works, and ends through `Ending::end`:

```rust
use weforge_conventions::{Ending, Exit, output};

fn main() -> Exit {
    let Ok(ending) = Ending::install() else {
        return Exit::Failed;
    };
    let mut total = 0_u64;
    for number in 1..=1_000_u64 {
        if ending.stop().is_requested() {
            let _ = output::diagnostic("sum", "interrupted");
            ending.end(Exit::Failed)
        }
        total += number;
    }
    let written = output::stdout(&format!("{total}\n"));
    ending.end(output::finish("sum", written, Exit::Done))
}
```

`Ending::end` exits with the given status, unless a signal arrived, in which
case the signal ends the process. `output::finish` turns a result that could
not be written into a failure.

## Platforms

Linux and macOS. The crate is tested on x86_64 Linux and compile-checked for
macOS on Apple Silicon.

## Licence

[MIT](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/LICENSE).
