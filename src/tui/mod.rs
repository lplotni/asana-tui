//! The terminal UI. [`run`] owns the terminal and the event loop; state lives
//! in [`app`], drawing in [`ui`].

pub mod app;
pub mod board;
pub mod dance;
pub mod images;
pub mod keys;
pub mod paste;
pub mod picker;
pub mod theme;
pub mod tint;
pub mod ui;
pub mod writes;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::crossterm::event::{self, Event};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::api::Client;
use crate::config::{Config, SearchMode};
use crate::core;
use crate::editor;
use app::{App, Effect, Msg};
use theme::Theme;

/// How long quitting waits for unfinished writes.
const WRITE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How often an animation draws its next frame (spec F23).
const FRAME: std::time::Duration = std::time::Duration::from_millis(40);

/// Runs the TUI until the user quits, on the board of `project` if given,
/// else on the Inbox. The theme (including the terminal color query) is
/// resolved before the terminal enters raw mode.
pub async fn run(
    config: Config,
    client: Client,
    project: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    // The theme choice comes from the config (env, then file); NO_COLOR stays
    // environment-only.
    let theme = Theme::load(|key| match key {
        "ASN_THEME" => config.theme.clone(),
        _ => std::env::var(key).ok(),
    })?;
    let client = Arc::new(client);
    let workspace: Arc<str> = config.workspace.into();
    let search = config.search;
    let (tx, mut rx) = unbounded_channel();
    // Writes are awaited on quit so a change made just before `q` isn't lost.
    let mut writes = JoinSet::new();

    // ratatui::init enters raw mode and the alternate screen, and installs a
    // panic hook that restores the terminal before the panic is printed.
    let mut terminal = ratatui::init();
    // Focus reports let a refresh back off in the background (F30), and
    // bracketed paste sends a paste in one piece (F33c). They're switched
    // off wherever raw mode is restored, the panic hook included.
    terminal_reports(true);
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        terminal_reports(false);
        restore(info);
    }));
    // Ask the terminal which graphics protocol it speaks before the input
    // reader starts, so the reader doesn't swallow the answer.
    let picker = ratatui_image::picker::Picker::from_query_stdio()
        .unwrap_or_else(|_| ratatui_image::picker::Picker::halfblocks());
    let mut images = images::ImageCache::new(picker);
    let input = Arc::new(InputGate::default());
    spawn_input_reader(tx.clone(), input.clone());
    let editor = editor::editor_command(|key| std::env::var(key).ok());
    spawn_refresh_timer(tx.clone(), config.refresh);

    let (mut app, effects) = match project {
        Some(project_gid) => App::new_on_board(project_gid),
        None => App::new(),
    };
    app.animations = config.animations;
    app.set_refresh(config.refresh);
    app.seed_dances(std::hash::BuildHasher::hash_one(
        &std::collections::hash_map::RandomState::new(),
        (),
    ));
    app.update(Msg::Resize(ui::sizes(terminal.size()?.into())));
    let mut next_frame: Option<Instant> = None;
    run_effects(effects, &client, &workspace, search, &tx, &mut writes);

    let result = loop {
        let drawn = terminal.draw(|frame| {
            let shown = ui::render(frame, &app, &theme, now());
            images.draw(frame, &app, &shown);
        });
        if let Err(err) = drawn {
            break Err(err.into());
        }
        // While an animation plays, a frame is due every FRAME, however
        // many other messages arrive in between.
        let msg = if app.animating() {
            let due = *next_frame.get_or_insert_with(|| Instant::now() + FRAME);
            match tokio::time::timeout_at(due, rx.recv()).await {
                Ok(msg) => msg,
                Err(_) => {
                    next_frame = Some(due + FRAME);
                    Some(Msg::Frame)
                }
            }
        } else {
            next_frame = None;
            rx.recv().await
        };
        let Some(msg) = msg else {
            break Ok(());
        };
        app.now = now();
        let effects = app.update(msg);
        let (edits, effects): (Vec<_>, Vec<_>) = effects
            .into_iter()
            .partition(|e| matches!(e, Effect::EditExternal { .. }));
        for edit in edits {
            if let Effect::EditExternal {
                kind,
                task_gid,
                initial,
            } = edit
            {
                let text = edit_in_terminal(&mut terminal, &input, &editor, initial).await;
                let _ = tx.send(Msg::Written {
                    kind,
                    task_gid,
                    text,
                });
            }
        }
        run_effects(effects, &client, &workspace, search, &tx, &mut writes);
        while writes.try_join_next().is_some() {}
        if app.should_quit {
            break Ok(());
        }
    };

    terminal_reports(false);
    ratatui::restore();
    let unfinished = finish_writes(&mut writes, WRITE_GRACE).await;
    if unfinished > 0 {
        eprintln!("{unfinished} change(s) may not have reached Asana; check with `asn inbox`");
    }
    result
}

/// Lets the event loop stop the input reader while another program (the
/// editor) owns the terminal, so none of its keystrokes are stolen.
#[derive(Default)]
struct InputGate {
    paused: AtomicBool,
    /// Set by the reader once it has seen `paused` and stopped reading.
    idle: AtomicBool,
}

impl InputGate {
    /// Stops the reader and waits until it confirms (at most 1 s).
    async fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !self.idle.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    fn resume(&self) {
        self.idle.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
    }
}

/// Suspends the TUI, runs the editor in the foreground with `initial`, and
/// restores the TUI. Returns the text, or `None` if cancelled or it failed.
async fn edit_in_terminal(
    terminal: &mut ratatui::DefaultTerminal,
    input: &InputGate,
    editor: &str,
    initial: String,
) -> Option<String> {
    input.pause().await;
    terminal_reports(false);
    ratatui::restore();
    let editor = editor.to_owned();
    let text = tokio::task::spawn_blocking(move || editor::edit(&editor, &initial))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    let _ = ratatui::crossterm::terminal::enable_raw_mode();
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::EnterAlternateScreen
    );
    terminal_reports(true);
    let _ = terminal.clear();
    input.resume();
    text
}

/// Reads terminal events on a dedicated thread so the UI never waits on them.
/// While the gate is paused it doesn't read at all.
fn spawn_input_reader(tx: UnboundedSender<Msg>, gate: Arc<InputGate>) {
    std::thread::spawn(move || {
        loop {
            if gate.paused.load(Ordering::SeqCst) {
                gate.idle.store(true, Ordering::SeqCst);
                #[expect(
                    clippy::disallowed_methods,
                    reason = "the reader has a thread of its own"
                )]
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            match event::poll(std::time::Duration::from_millis(50)) {
                Ok(true) if !gate.paused.load(Ordering::SeqCst) => {}
                Ok(_) => continue,
                Err(_) => break,
            }
            let msg = match event::read() {
                Ok(Event::Key(key)) => Msg::Key(key),
                Ok(Event::Paste(text)) => Msg::Paste(text),
                Ok(Event::Resize(width, height)) => {
                    Msg::Resize(ui::sizes(ratatui::layout::Rect::new(0, 0, width, height)))
                }
                Ok(Event::FocusGained) => Msg::Focus(true),
                Ok(Event::FocusLost) => Msg::Focus(false),
                Ok(_) => continue,
                Err(_) => break,
            };
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
}

#[expect(clippy::too_many_lines, reason = "one arm per Effect")]
fn run_effects(
    effects: Vec<Effect>,
    client: &Arc<Client>,
    workspace: &Arc<str>,
    search: SearchMode,
    tx: &UnboundedSender<Msg>,
    writes: &mut JoinSet<()>,
) {
    for effect in effects {
        let (client, workspace, tx) = (client.clone(), workspace.clone(), tx.clone());
        let is_write = matches!(
            effect,
            Effect::MarkRead { .. }
                | Effect::CreateTask { .. }
                | Effect::SetCompleted { .. }
                | Effect::Assign { .. }
                | Effect::PostComment { .. }
                | Effect::UploadImages { .. }
                | Effect::AddToProject { .. }
                | Effect::MoveToSection { .. }
                | Effect::SetField { .. }
                | Effect::SaveNotes { .. }
        );
        let task = async move {
            let msg = match effect {
                Effect::LoadInbox { target } => Msg::InboxLoaded(
                    core::inbox_pages(&client, &workspace, target, None, |_| true)
                        .await
                        .map_err(|e| e.to_string()),
                ),
                Effect::LoadBoard { project_gid } => {
                    let result = core::board(&client, &project_gid)
                        .await
                        .map_err(|e| e.to_string());
                    Msg::BoardLoaded {
                        project_gid,
                        result,
                    }
                }
                Effect::CreateTask {
                    project_gid,
                    section,
                    lane,
                    name,
                    local_gid,
                } => {
                    let section_gid = section.as_ref().map(|s| s.gid.as_str());
                    // In a lane, the new task gets the lane's option as it's
                    // created (F32a).
                    let select = lane
                        .as_ref()
                        .map(|lane| (lane.field.gid.as_str(), lane.option.gid.as_str()));
                    let result =
                        core::create_task(&client, &project_gid, section_gid, &name, select)
                            .await
                            .map(|created| app::Created {
                                gid: created.task.gid,
                                section_error: created.section_error.map(|e| e.to_string()),
                            })
                            .map_err(|e| e.to_string());
                    Msg::TaskCreated {
                        project_gid,
                        section,
                        name,
                        local_gid,
                        result,
                    }
                }
                Effect::SetField {
                    task_gid,
                    field,
                    option,
                } => {
                    let result =
                        core::set_select_field(&client, &task_gid, &field, option.as_ref())
                            .await
                            .map_err(|e| e.to_string());
                    Msg::FieldSet { task_gid, result }
                }
                Effect::LoadMore { offset } => Msg::MoreLoaded(
                    core::inbox_pages(&client, &workspace, 1, Some(&offset), |_| true)
                        .await
                        .map_err(|e| e.to_string()),
                ),
                Effect::ScheduleDetail { gid } => {
                    tokio::time::sleep(app::DETAIL_DWELL).await;
                    Msg::DetailDue { gid }
                }
                Effect::LoadDetail { gid } => {
                    let result = core::task_detail(&client, &gid)
                        .await
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    Msg::DetailLoaded { gid, result }
                }
                Effect::OpenUrl { url } => {
                    open_in_browser(&url);
                    return;
                }
                Effect::LoadImage {
                    attachment_gid,
                    url,
                } => {
                    let result = match crate::api::attachments::download(
                        &url,
                        images::MAX_IMAGE_BYTES,
                    )
                    .await
                    {
                        Ok(bytes) => tokio::task::spawn_blocking(move || images::decode(&bytes))
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                            .map(Arc::new),
                        Err(err) => Err(err.to_string()),
                    };
                    Msg::ImageLoaded {
                        attachment_gid,
                        result,
                    }
                }
                Effect::PostComment {
                    task_gid,
                    local_gid,
                    text,
                    mentions,
                } => {
                    let result = core::comment(&client, &task_gid, &text, &mentions)
                        .await
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    Msg::CommentPosted {
                        task_gid,
                        local_gid,
                        result,
                    }
                }
                Effect::ReadPastedFiles {
                    task_gid,
                    paths,
                    text,
                } => {
                    let read = tokio::task::spawn_blocking(move || paste::read_images(&paths))
                        .await
                        .unwrap_or_else(|e| Err(Some(e.to_string())));
                    match read {
                        Ok(images) => Msg::Pasted {
                            task_gid,
                            images,
                            text: String::new(),
                            problem: None,
                        },
                        Err(problem) => Msg::Pasted {
                            task_gid,
                            images: Vec::new(),
                            text,
                            problem,
                        },
                    }
                }
                Effect::ReadClipboard { task_gid } => {
                    let read = tokio::task::spawn_blocking(paste::clipboard_images)
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    let (images, problem) = match read {
                        Ok(images) => (images, None),
                        Err(problem) => (Vec::new(), Some(problem)),
                    };
                    Msg::Pasted {
                        task_gid,
                        images,
                        text: String::new(),
                        problem,
                    }
                }
                Effect::UploadImages {
                    task_gid,
                    local_gid,
                    images,
                } => {
                    let (attached, error) =
                        match core::attach_all(&client, &task_gid, &images).await {
                            Ok(attachments) => (attachments.len(), None),
                            Err((attached, err)) => (attached, Some(err.to_string())),
                        };
                    Msg::ImagesUploaded {
                        task_gid,
                        local_gid,
                        attached,
                        error,
                    }
                }
                // Needs the terminal; handled by the event loop.
                Effect::EditExternal { .. } => return,
                Effect::SaveNotes {
                    task_gid,
                    text,
                    mentions,
                    images,
                    expected_notes,
                } => {
                    let result = core::set_notes(
                        &client,
                        &task_gid,
                        &text,
                        &mentions,
                        &images,
                        expected_notes.as_deref(),
                    )
                    .await
                    .map_err(|err| app::SaveFailure {
                        message: err.to_string(),
                        // Never lose what the user wrote.
                        kept_at: editor::save_recovery(&format!("description-{task_gid}"), &text)
                            .ok()
                            .map(|path| path.display().to_string()),
                    });
                    Msg::NotesSaved { task_gid, result }
                }
                Effect::ScheduleSearch { seq } => {
                    tokio::time::sleep(picker::SEARCH_DEBOUNCE).await;
                    Msg::SearchDue { seq }
                }
                Effect::Assign { task_gid, assignee } => {
                    let result = core::assign(&client, &task_gid, assignee.as_deref())
                        .await
                        .map_err(|e| e.to_string());
                    Msg::Assigned { task_gid, result }
                }
                Effect::SearchPeople { query, seq } => Msg::PeopleFound {
                    seq,
                    result: core::search_users(&client, &workspace, &query)
                        .await
                        .map_err(|e| e.to_string()),
                },
                Effect::SetCompleted {
                    task_gid,
                    name,
                    completed,
                } => {
                    let result = core::set_completed(&client, &task_gid, completed)
                        .await
                        .map_err(|e| e.to_string());
                    Msg::CompletedSet {
                        task_gid,
                        name,
                        completed,
                        result,
                    }
                }
                Effect::SearchMentions { query, seq } => Msg::MentionsFound {
                    seq,
                    result: core::search_mentions(&client, &workspace, &query)
                        .await
                        .map_err(|e| e.to_string()),
                },
                Effect::SearchProjects { query, seq } => Msg::ProjectsFound {
                    seq,
                    result: core::search_projects(&client, &workspace, &query)
                        .await
                        .map_err(|e| e.to_string()),
                },
                Effect::SearchTasks { query, seq } => Msg::TasksFound {
                    seq,
                    result: core::search_tasks(&client, &workspace, &query, search)
                        .await
                        .map_err(|e| e.to_string()),
                },
                Effect::LoadSections { project_gid } => {
                    let result = core::sections(&client, &project_gid)
                        .await
                        .map_err(|e| e.to_string());
                    Msg::SectionsLoaded {
                        project_gid,
                        result,
                    }
                }
                Effect::AddToProject {
                    task_gid,
                    project,
                    section,
                } => {
                    let section_gid = section.as_ref().map(|s| s.gid.as_str());
                    let result =
                        core::add_to_project(&client, &task_gid, &project.gid, section_gid)
                            .await
                            .map_err(|e| e.to_string());
                    Msg::AddedToProject {
                        task_gid,
                        project_gid: project.gid,
                        result,
                    }
                }
                Effect::MoveToSection {
                    task_gid,
                    project_gid,
                    section,
                    previous,
                } => {
                    let result = core::move_to_section(&client, &task_gid, &section.gid)
                        .await
                        .map_err(|e| e.to_string());
                    Msg::MovedToSection {
                        task_gid,
                        project_gid,
                        section,
                        previous,
                        result,
                    }
                }
                Effect::MarkRead { gids, read } => {
                    let outcome = core::mark_read(&client, &workspace, &gids, read).await;
                    // Only a total failure undoes everything; otherwise only
                    // the GIDs Asana didn't update are undone.
                    let result = match outcome.error {
                        Some(err) if outcome.failed.len() == gids.len() => Err(err.to_string()),
                        _ => Ok(outcome.failed),
                    };
                    Msg::Marked { gids, read, result }
                }
            };
            let _ = tx.send(msg);
        };
        if is_write {
            writes.spawn(task);
        } else {
            tokio::spawn(task);
        }
    }
}

/// Turns the terminal's focus reports (F30) and bracketed paste (F33c) on
/// or off. Off wherever raw mode is restored, so neither the shell nor
/// `$EDITOR` gets `^[[I`/`^[[O` or paste markers.
fn terminal_reports(on: bool) {
    use ratatui::crossterm::event::{
        DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
    };
    let mut out = std::io::stdout();
    let _ = if on {
        ratatui::crossterm::execute!(out, EnableFocusChange, EnableBracketedPaste)
    } else {
        ratatui::crossterm::execute!(out, DisableFocusChange, DisableBracketedPaste)
    };
}

/// Sends [`Msg::Tick`] every `every` (the `refresh` setting, F30): the
/// Inbox, the board on screen and the shown detail reload on each.
fn spawn_refresh_timer(tx: UnboundedSender<Msg>, every: std::time::Duration) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(every);
        interval.tick().await; // The first tick fires immediately.
        loop {
            interval.tick().await;
            if tx.send(Msg::Tick).is_err() {
                break;
            }
        }
    });
}

/// Opens `url` with the system's default handler, without touching the TUI.
fn open_in_browser(url: &str) {
    if let Some(mut command) = browser_command(url) {
        let _ = command.spawn();
    }
}

/// The command that opens `url`: only `https://` links, and without the
/// Asana token in the child's environment.
fn browser_command(url: &str) -> Option<std::process::Command> {
    if !url.starts_with("https://") {
        return None;
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = std::process::Command::new(opener);
    command
        .arg(url)
        .env_remove("ASANA_TOKEN")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Some(command)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Waits up to `timeout` for unfinished writes. Returns how many didn't finish.
async fn finish_writes(writes: &mut JoinSet<()>, timeout: std::time::Duration) -> usize {
    let all_done = async { while writes.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(timeout, all_done).await;
    writes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn the_browser_never_receives_the_asana_token() {
        let command = browser_command("https://app.asana.com/0/0/1").unwrap();

        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_owned())
            .collect();
        assert!(removed.iter().any(|k| k == "ASANA_TOKEN"), "{removed:?}");
    }

    #[test]
    fn only_https_links_are_opened() {
        assert!(browser_command("file:///etc/passwd").is_none());
        assert!(browser_command("javascript:alert(1)").is_none());
        assert!(browser_command("https://app.asana.com/0/0/1").is_some());
    }

    #[tokio::test]
    async fn quitting_waits_for_a_write_that_is_still_in_flight() {
        let landed = Arc::new(AtomicBool::new(false));
        let mut writes = JoinSet::new();
        let flag = landed.clone();
        writes.spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            flag.store(true, Ordering::SeqCst);
        });

        let unfinished = finish_writes(&mut writes, Duration::from_secs(5)).await;

        assert_eq!(unfinished, 0);
        assert!(landed.load(Ordering::SeqCst), "the write was dropped");
    }

    #[tokio::test]
    async fn quitting_gives_up_after_the_timeout_and_reports_what_is_left() {
        let mut writes = JoinSet::new();
        writes.spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });

        let unfinished = finish_writes(&mut writes, Duration::from_millis(50)).await;

        assert_eq!(unfinished, 1);
    }
}
