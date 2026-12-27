# imp

A Discord agent in Rust: one binary on nanocode and one Postgres database.

Before finishing a change: `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`.

For frontend work, use `packages/ui` for reusable tokens and components and `apps/` for whole apps. Run `npm run build` after changing tokens or primitives, `npm test` to check generated assets, and `npm run preview` to open the design viewer.
