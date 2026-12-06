# Working on mux

`just lint test` is what a change has to pass, and `just ci` is everything
the workflow runs. A rule that a check holds is not written here: the
check states it, and what to do, when it fails.

What no check can tell:

- **One issue, one pull request.** The issue says the problem, what is in
  scope and what is out, and how the result is verified. The pull request
  closes it and does nothing else.
- **Look before writing.** A function that already does the job is used,
  not written again. Decisions are made in `model`. `fs`, `web`, `ssh` and
  `peer` each adapt one kind of place to it and decide nothing. `cli`
  reads the command line and prints.
- **A fault is fixed at its cause**, starting with a test that fails
  because of it, never with a special case around it.
- **Measure first.** No optimisation without figures from before and
  after, one change at a time. The figures go in `docs/performance.md`,
  also for what did not help.
- **Easy to guess.** A command works out what to do from the places it is
  given. There is no configuration file, every error says what to do
  next, and `--json` says everything the text for people says.
- **Proofs.** When a module named in `PROVEN_MODULES` (`xtask/src/main.rs`)
  changes, `just proofs` has to pass again. It needs Lean, and no workflow
  runs it.
- **Not what mux is:** a service with accounts, a history of old
  versions, a mounted file system, a web client with cookies or logins,
  an anonymity tool, a program with a window.
