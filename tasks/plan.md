# Implementation Plan: pasting images (F33)

Source of truth: [`docs/SPEC-board.md`](../docs/SPEC-board.md) F33, and [ADR-012](../docs/decisions/ADR-012-pasted-images-are-task-attachments.md). Tasks with acceptance criteria: [`todo.md`](todo.md). Earlier plans: [`v0.1/`](v0.1/plan.md), [`v0.2-v0.4/`](v0.2-v0.4/plan.md).

## Overview

Paste an image into the comment or description editor. The image is uploaded to the task (`POST /attachments`). A comment is posted after its images, and a description writes them inline as `<img data-asana-gid="…"/>`. Images come from a pasted file path (bracketed paste) or from the clipboard on `Ctrl-v` (`arboard`). The CLI comes first: `asn attach <task> <file>…`.

## Architecture Decisions

- **The upload is one API call, `Client::upload_attachment`,** with the file as `api::attachments::Upload` (name and bytes, shared). It sends multipart through the client's `send`, so it gets the token, the 429 retry and error mapping, and its own 5-minute timeout. reqwest's `multipart` feature is needed; it's not a new crate.
- **Labels work like mentions.** `[image: name]` in the text stands for an image, and `core::mention` gets the pure functions: naming a label, removing labels from comment text, and (F33e) `<img>` in rich text. What travels with editor text becomes one `Draft` (text, mentions, images), used for drafts, comments being posted, and `$EDITOR`.
- **A comment uploads, then posts, in one effect.** `PostComment` carries the images, and `core::comment_with_images` uploads them before posting. `CommentPosted` says how many were attached before a refusal, so the draft drops their labels. (Built first as two effects, upload then post. But a quit waits only for writes in flight, so quitting during the upload would have lost the comment's text without a warning. Fixed after T59.) `core::comment` and the CLI stay as they are.
- **Descriptions upload inside the save: one effect.** `core::set_notes` checks the description, uploads, then writes. A failure goes down the existing `NotesSaved` path, which keeps the text in the recovery file.
- **Getting images is I/O, so it's an effect** (ADR-002): reading pasted files and reading the clipboard run in the event loop and come back as one `Msg::Pasted`. The app drops it if that editor is no longer open.
- **Bracketed paste changes only the editor.** Elsewhere a paste is replayed key by key, as terminals sent it before.

## Task List

- [x] T55: `asn attach` (F33a)
- [x] T56: Images in the comment editor (F33b)
- [x] T57: Paste a file path (F33c)
- [x] T58: `Ctrl-v` pastes from the clipboard (F33d)
- [x] T59: Images in descriptions (F33e)

### Checkpoint: images
- [x] fmt, clippy and tests pass
- [x] Docs: `cli.md`, `tui.md`, `asana-api.md` and the skill
- [ ] Left to the user: I1 (`asn attach` on a throwaway task) and I2 (an inline image in a description)

## Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Asana wants the upload differently (field names, content type) | High: nothing attaches | The request follows Asana's reference and curl example; wiremock pins it. I1 is the live check. |
| `<img>` between text lines is refused, or shows oddly | Med: descriptions with images don't save | The label sits on its own line, as the docs' example does. A refusal keeps the text in the recovery file. I2 is the live check. |
| A retry after a partial failure attaches an image twice | Med | The draft drops the labels of attached images; app tests cover a failed image and a failed comment. |
| Bracketed paste breaks pasting outside the editor | Med | Outside the editor a paste is replayed as keys; an app test pastes into the search. |
| `arboard` doesn't build for a release target | Med | It's pure Rust on Linux (x11rb) and uses system frameworks on macOS. CI builds on macOS and Ubuntu, and each release target is built natively. |
