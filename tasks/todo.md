# Tasks: pasting images (F33)

Plan: [`plan.md`](plan.md). Spec: [`docs/SPEC-board.md`](../docs/SPEC-board.md) F33.

### - [ ] T55: `asn attach` (F33a)

**Description:** `api::attachments` gets `Upload` (name and bytes), `MAX_UPLOAD_BYTES` (100 MB) and `Client::upload_attachment(parent, &Upload)`: a multipart `POST /attachments` with `parent` and `file` (file name, content type from the extension), sent through `send` with a 5-minute timeout. `core::attach` wraps it. `asn attach <TASK_GID> <FILE>…` reads every file first, then uploads them in order and prints each attachment's GID.

**Acceptance criteria:**
- [ ] The request is multipart with `parent`, the file name, its content type and bytes, and asks for `ATTACHMENT_FIELDS`; the attachment comes back.
- [ ] A 429 sends the file again.
- [ ] A missing file or one over 100 MB exits 1, naming it, before any request.
- [ ] `asn --help` lists `attach`; `cli.md`, `asana-api.md` and the skill describe it, and `tests/skill.rs` passes.

**Verification:** `cargo test` (wiremock, CLI), clippy, fmt.

**Files likely touched:** `Cargo.toml`, `Cargo.lock`, `src/api/attachments.rs`, `src/api/mod.rs`, `src/core/mod.rs`, `src/main.rs`, `tests/api_task.rs`, `tests/cli.rs`, `docs/cli.md`, `docs/asana-api.md`, `skills/asn/SKILL.md`

**Estimated scope:** M

---

### - [ ] T56: Images in the comment editor (F33b)

**Description:** `core::mention` gets image labels: `Image { label, file }`, naming (`[image: name]`, numbered when taken, brackets replaced) and removing labels from comment text. `Draft { text, mentions, images }` replaces the `(String, Vec<Mention>)` pairs for drafts and comments being posted, and `$EDITOR` keeps the images. `Msg::Pasted` inserts images as labels on their own lines. `Ctrl-s` on a comment with images sends `UploadImages`. `ImagesUploaded` posts the text without labels (or, when nothing's left, toasts and reloads the detail), or on failure keeps a draft without the attached images.

**Acceptance criteria:**
- [ ] Pasted images go in as labels on their own lines, at the cursor; a used name gets a number.
- [ ] `Ctrl-s` uploads the images whose labels are in the text, in label order, then posts the text without labels; the comment shows at once.
- [ ] Only images: no comment, the toast says `Image attached`, and the detail reloads.
- [ ] A refused image or comment leaves the comment off screen and a draft without the attached images' labels.
- [ ] `Esc` and `Ctrl-o` keep the images; a deleted label drops its image.
- [ ] A paste for an editor that has closed, or is on another task, is dropped.

**Verification:** `cargo test` (pure functions, app tests), clippy, fmt.

**Dependencies:** T55

**Files likely touched:** `src/core/mention.rs`, `src/tui/app.rs`, `src/tui/app_tests.rs`, `src/tui/mod.rs`

**Estimated scope:** L

---

### - [ ] T57: Paste a file path (F33c)

**Description:** The TUI turns bracketed paste on with focus reports and off wherever raw mode is restored. `Event::Paste` becomes `Msg::Paste`. In the editor, a paste that is only paths to image files sends `ReadPastedFiles`, which reads them (100 MB at most, must start like an image) and answers with `Msg::Pasted`, or with the text to insert. Any other paste goes in as text in one piece. Outside the editor a paste is replayed as keys.

**Acceptance criteria:**
- [ ] Paths are read from escaped spaces, quotes, `file://` URLs and several files; a relative path or a non-image is text.
- [ ] A text paste goes into the editor in one piece, line breaks kept, without the mention picker.
- [ ] A file that can't be used goes in as text, with a toast saying why (none when it doesn't exist).
- [ ] A paste into the search outside the editor works as before.
- [ ] `tui.md` describes pasting.

**Verification:** `cargo test`, clippy, fmt.

**Dependencies:** T56

**Files likely touched:** `src/tui/mod.rs`, `src/tui/app.rs`, `src/tui/app_tests.rs`, `src/core/mention.rs` or a new pure module, `docs/tui.md`

**Estimated scope:** M

---

### - [ ] T58: `Ctrl-v` pastes from the clipboard (F33d)

**Description:** Add `arboard`. `Ctrl-v` in the editor sends `ReadClipboard`: image files on the clipboard are read as in T57; otherwise the clipboard image is encoded as a PNG named `Pasted image.png`. The answer is `Msg::Pasted`, or a toast `No image on the clipboard`. The footer and key hints add `Ctrl-v image`.

**Acceptance criteria:**
- [ ] `Ctrl-v` in the editor sends `ReadClipboard` and doesn't page down.
- [ ] RGBA clipboard data becomes a PNG that decodes to the same size.
- [ ] The footer and hints include `Ctrl-v image`.
- [ ] `tui.md` describes `Ctrl-v`.

**Verification:** `cargo test`, clippy, fmt.

**Dependencies:** T57

**Files likely touched:** `Cargo.toml`, `Cargo.lock`, `src/tui/mod.rs`, `src/tui/app.rs`, `src/tui/app_tests.rs`, `src/tui/ui.rs`, `docs/tui.md`

**Estimated scope:** M

---

### - [ ] T59: Images in descriptions (F33e)

**Description:** `core::mention::rich_text` takes images (label and attachment GID) and writes `<img data-asana-gid="…"/>` for their labels. `core::set_notes` takes images: it checks the description, uploads them, then writes. `SaveNotes` carries the editor's images.

**Acceptance criteria:**
- [ ] Rich text with an image label has `<img data-asana-gid="…"/>` in its place; mentions still work beside it.
- [ ] `set_notes` with images: check, upload, write; a conflict uploads nothing.
- [ ] `Ctrl-s` on a description with images sends them with `SaveNotes`; a refusal keeps the text in the recovery file, as today.
- [ ] `tui.md` describes images in descriptions and that they don't survive the next edit.

**Verification:** `cargo test` (wiremock, pure functions, app tests), clippy, fmt.

**Dependencies:** T56

**Files likely touched:** `src/core/mention.rs`, `src/core/mod.rs`, `src/tui/app.rs`, `src/tui/app_tests.rs`, `src/tui/mod.rs`, `tests/api_task.rs`, `docs/tui.md`

**Estimated scope:** M
