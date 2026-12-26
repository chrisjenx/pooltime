//! Images and completions in what the owner writes.

use super::dialog::{page_of, sample, samples};
use super::*;
use crate::fleet::proto::{capability, server_capability, CommandInfo};

fn takes_images(a: &mut App) {
    let of = server_capability::ASSISTANT_IMAGES.to_owned();
    a.snap.server_capabilities.push(of);
}

fn picture(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, b"\x89PNG").unwrap();
    path
}

fn images(a: &App, act: &Action) -> Vec<(u32, String)> {
    let name = |p: std::path::PathBuf| p.file_name().unwrap().to_str().unwrap().to_owned();
    let all = a.images_with(act).into_iter();
    all.map(|(n, p)| (n, name(p))).collect()
}

/// With nothing being written an image starts that, as a note to the option under the pointer.
#[test]
fn an_image_goes_in_a_note_and_with_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = sample(4);
    takes_images(&mut a);
    let now = Instant::now();
    let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert_eq!(a.handle_key(ctrl_v, now), Action::PasteImage);
    a.add_image(picture(&dir, "a.png"), now);
    type_text(&mut a, "like this, ");
    assert_eq!(a.handle_key(ctrl_v, now), Action::PasteImage);
    a.add_image(picture(&dir, "b.png"), now);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("Note: [Image #1] like this, [Image #2]"),
        "{text}"
    );
    let buf = rendered(&a, 120, 40);
    let (x, y) = find(&buf, "[Image #1]");
    let tag = Modifier::BOLD | Modifier::UNDERLINED;
    assert!(buf[(x, y)].modifier.contains(tag));
    assert!(footer(&a).contains("ctrl+v image"), "{}", footer(&a));
    // The first is taken out again.
    press(&mut a, KeyCode::Home);
    for _ in 0..3 {
        press(&mut a, KeyCode::Delete);
    }
    press(&mut a, KeyCode::Enter);
    let mut all = held_out(&mut a);
    all.retain(|x| matches!(x, Action::AssistantAnswers { .. }));
    assert_eq!(images(&a, &all[0]), [(2, "b.png".to_owned())]);
    // An image that can't be read brings the words back, and the image with them.
    let Action::AssistantAnswers { id, text, .. } = all.remove(0) else {
        panic!();
    };
    a.assistant_restore(id, text, "image 2 can't be read".into(), false, now);
    let shown = screen(&a, 120, 40);
    assert!(shown.contains("not sent: image 2 can't be read"), "{shown}");
    assert!(shown.contains("[Image #2]"), "{shown}");
    assert!(a.assistant_unsent().concat().contains("b.png"));
}

#[test]
fn what_takes_no_image_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let status = |a: &App| a.status.as_ref().unwrap().text.clone();
    let mut a = sample(4);
    a.add_image(picture(&dir, "a.png"), now);
    assert_eq!(
        status(&a),
        "this fleet server takes no images in an answer yet"
    );
    assert!(!footer(&a).contains("ctrl+v"));
    takes_images(&mut a);
    let big = dir.path().join("big.png");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(26 << 20).unwrap();
    a.add_image(big, now);
    assert_eq!(status(&a), "that image is over 25 MB");
    assert!(!screen(&a, 120, 40).contains("[Image"));
}

#[test]
fn an_image_on_the_line_starts_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = line::fleet(sample(4));
    ch(&mut a, '/');
    // A dropped file is one too.
    let path = picture(&dir, "drop.png");
    a.paste(path.to_str().unwrap(), Instant::now());
    type_text(&mut a, "make it look so");
    let Action::Dispatch { prompt, images, .. } = press(&mut a, KeyCode::Enter) else {
        panic!("{}", screen(&a, 120, 40));
    };
    assert_eq!(prompt, "[Image #1] make it look so");
    assert_eq!(images, [(1, path)]);
}

/// `a` with a session machine that lists files, writing its own words with `@src` in them.
fn files(needs: Vec<Value>, n: usize) -> App {
    files_at(page_of(needs), n)
}

pub fn files_at(mut a: App, n: usize) -> App {
    for m in &mut a.snap.machines {
        m.capabilities.push(capability::LIST_FILES.into());
    }
    ch(&mut a, ' ');
    type_text(&mut a, "see @src");
    let id = a.assistant.saying().unwrap().1.to_owned();
    let all = (0..n).map(|n| format!("src/file{n:02}.rs")).collect();
    a.files_answered(id, "src".into(), all);
    a
}

/// The list opens under what is written, at the column of the words, and nothing moves for it.
#[test]
fn completions_open_in_place() {
    for (w, h) in [(120, 40), (80, 24), (170, 50)] {
        let mut a = files(samples("needs_you", &[4]), 12);
        let with = lines_of(&a, w, h);
        let foot = with.last().unwrap().trim().to_owned();
        assert_eq!(foot, "tab/enter take it · ↑↓ pick · esc close the list");
        let at = row_with(&with, "@src/file00.rs");
        let words = with[at - 1].find("see @src").expect("under the words");
        let words = with[at - 1][..words].chars().count();
        let list = with[at][..with[at].find("@src").unwrap()].chars().count();
        assert_eq!(words, list, "{w}x{h}: {with:#?}");
        let names = with.iter().filter(|l| l.contains("@src/file")).count();
        assert!((3..=8).contains(&names), "{names}: {with:#?}");
        press(&mut a, KeyCode::Esc);
        let without = lines_of(&a, w, h);
        assert_eq!(with[..at], without[..at], "{w}x{h}");
        assert!(!without.concat().contains("@src/file"));
        assert!(a.assistant.writing(), "esc closed the list only");
    }
}

/// `enter` takes the pick, and its second press in passing sends nothing.
#[test]
fn enter_takes_a_completion_and_sends_nothing() {
    let mut a = files(samples("needs_you", &[4]), 2);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let now = Instant::now();
    a.handle_key(enter, now);
    a.handle_key(enter, now + Duration::from_millis(100));
    assert!(a.assistant.writing());
    assert_eq!(a.assistant.typing_mut().text, "see @src/file00.rs ");
    a.handle_key(enter, now + Duration::from_millis(200));
    assert!(!a.assistant.writing());
}

/// On the line the list is over it, and a skill's bare name offers that skill.
#[test]
fn a_skills_name_on_the_line_offers_it() {
    let mut a = line::fleet(sample(4));
    for m in &mut a.snap.machines {
        let ship = json!({"name": "ship", "kind": "skill", "description": "ship it"});
        m.resources.commands = vec![serde_json::from_value::<CommandInfo>(ship).unwrap()];
        m.profiles.clear();
    }
    let offered =
        |a: &App| -> Vec<String> { a.suggestions().into_iter().map(|s| s.text).collect() };
    ch(&mut a, '/');
    let hint = "❯ the task, or / for a skill or command, @ for a machine";
    let before = lines_of(&a, 80, 24);
    assert_eq!(before[row_with(&before, "❯ the task")], hint);
    type_text(&mut a, "shi");
    assert!(offered(&a).is_empty());
    ch(&mut a, 'p');
    assert_eq!(offered(&a), ["/ship"]);
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "❯ /ship");
    assert!(lines[at + 1].starts_with("───"), "{lines:#?}");
    assert!(lines[at - 1].is_empty());
    assert_eq!(lines[..at - 1], before[..at - 1]);
    ch(&mut a, ' ');
    assert!(offered(&a).is_empty());
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Tab);
    assert_eq!(a.line_text().unwrap().text, "/ship ");
}
