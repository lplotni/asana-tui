# ADR-012: Pasted images are task attachments, inline only in descriptions

## Status
Accepted (extends [ADR-006](ADR-006-editor-overlay-with-external-escape.md) and [ADR-007](ADR-007-plain-text-with-rich-text-for-mentions.md))

## Date
2026-12-07

## Context
The user asked to paste images into the comment and description editor ([SPEC-board.md](../SPEC-board.md), F33). Two things stand in the way:
- **A terminal pastes text only.** With an image on the clipboard, Cmd-V sends the app nothing. A dragged file arrives as its path.
- **Asana's API has no images inside comments.** Its rich text allows `<img data-asana-gid="…"/>` only in tasks and project briefs, and `POST /attachments` takes a task, project or project brief as `parent`, never a story.

## Decision
- **An image is a task attachment.** `POST /attachments` uploads it to the task. In a comment, it's uploaded first and the comment posted after it. In a description, its label becomes `<img data-asana-gid="…"/>`, so it's inline.
- **The editor shows an image as a label**, `[image: Screenshot.png]`, on its own line, and remembers what it stands for, as it does for `@Name` mentions (ADR-007). Deleting the label removes the image. Drafts and `$EDITOR` keep the images as long as their labels are intact (ADR-006).
- **`asn` gets the image itself:** from a pasted file path (bracketed paste), or from the system clipboard on `Ctrl-v` with the `arboard` crate.
- **The CLI first** (ADR-001): `asn attach <task> <file>…`.
- **Images stay in memory.** Nothing is written to disk.

## Alternatives Considered
- **Shelling out to `pbpaste`/`osascript`, `wl-paste` or `xclip`.** No dependency, but a different tool per platform, some not installed by default, and no way to test it. `arboard` covers macOS, Windows and X11 (Wayland through XWayland) in one API.
- **Reading the clipboard through the terminal (OSC 52, Kitty's clipboard protocol).** OSC 52 carries text only, and many terminals turn reading off. Kitty's protocol works in Kitty only.
- **Writing `<img>` into a comment's `html_text` anyway.** Asana's docs list `<img>` for tasks and project briefs only, and say unsupported tags are rejected with a 400. Not tried.
- **Pasting the image's link into the comment.** An attachment's `download_url` expires in minutes, and a link is no better than the attachment itself.

## Consequences
- An image in a comment shows in Asana as the task's attachment, not inside the comment.
- A comment with images takes one request per image before the comment is posted. A failure part-way leaves the images uploaded so far attached, and the draft drops their labels so a retry doesn't attach them twice.
- Inline images in a description don't survive the next edit: the formatting guard counts them as formatting (ADR-007). Keeping them needs to know what plain `notes` holds for one (F33, I3).
- `Ctrl-v` is no longer the editor's page-down; `PageDown` is.
- Clipboard images are read on the machine `asn` runs on, so not over SSH.
