# Privacy & Build Sanitization Standard

This document defines the sanitization standard applied to source code, Git history, build pipelines, and compiled release binaries in this repository.

## 1. Source Code & Configuration

- **No local absolute paths**: Never hardcode developer machine paths (e.g., `C:\Users\...`, `/Users/...`, `/home/...`, or custom drive paths) in source code, scripts, or documentation.
- **No local mirror or credential files**: Local Cargo mirror configs (`.cargo/config.toml`), `.env` files, build outputs (`/target`, `/dist`), and IDE/tool directories must remain listed in `.gitignore`.
- **No personal identifiers**: Avoid embedding personal usernames, real emails, hostnames, or local tooling metadata in comments, docs, or commit messages.

## 2. Git History Hygiene

- Use a privacy-preserving Git email (such as `<id>+<username>@users.noreply.github.com`) for commits.
- Run the sanitization check script before pushing or tagging a release.
- If sensitive data was accidentally committed, rewrite history cleanly (e.g., via an orphan branch or `git filter-repo`) and force-push rather than only adding a follow-up removal commit.

## 3. Compiled Binary Sanitization (Rust)

By default, `rustc` embeds filesystem paths (including `CARGO_HOME` registry paths and workspace paths) into panic locations and debug metadata. Every release build **must** apply:

1. **Cargo release profile (`Cargo.toml`)**:
   ```toml
   [profile.release]
   opt-level = 3
   lto = "fat"
   codegen-units = 1
   panic = "abort"
   strip = true
   ```
2. **Compiler path remapping (`RUSTFLAGS`)**:
   - **Windows (PowerShell)**:
     ```powershell
     $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=/build --remap-path-prefix=$PWD=/src"
     cargo build --release
     ```
   - **macOS / Linux (Bash)**:
     ```bash
     RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src" cargo build --release
     ```

## 4. Automated Verification

Run the provided verification script before publishing any artifact:

- **Windows**:
  ```powershell
  powershell -ExecutionPolicy Bypass -File .\scripts\sanitize-check.ps1
  ```
- **macOS / Linux**:
  ```bash
  ./scripts/sanitize-check.sh
  ```

The script checks both:
1. All Git-tracked source and documentation files for absolute user paths or the current OS username.
2. Any compiled binaries under `dist/` or `target/release/` for embedded absolute paths or the current OS username.

CI workflows automatically enforce these checks before attaching binaries to a GitHub Release.
