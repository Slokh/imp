# imp

A Discord agent in Rust: one binary on nanocode and one Postgres database.

- nanocode owns the agent: model calls, Code Mode, web tools, the workspace, compaction and durability. Add a tool only for something the model can't do from the workspace or the web.
- A tool that returns server content returns only channels every reader of the current channel can read (`Turn::searchable`).
- Keep server names, member names and server content out of tracked files, commits and PRs.
- Replays (`imp replay`) cost about a real turn each on the production account. Run one only for a `src/instructions.md` change, with a small sample, after asking the maintainer.
