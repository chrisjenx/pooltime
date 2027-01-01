//! Pictures in words for the assistant: Ctrl+V and dropped files in the line at the bottom.

use std::path::PathBuf;

use super::*;

/// A made-up picture on disk.
fn picture(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, b"\x89PNG made up").unwrap();
    path
}

/// The page with the cursor in the line at the bottom.
fn line() -> Page_ {
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p
}

fn sent(a: Action) -> (String, String, Option<Pictures>) {
    let Action::Page(Do::Say {
        text,
        send_id,
        pictures,
        ..
    }) = a
    else {
        panic!("it was not sent: {a:?}");
    };
    (text, send_id, pictures)
}

#[test]
fn ctrl_v_and_a_dropped_file_put_a_tag_into_the_line_and_the_pictures_go_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (picture(&dir, "one.png"), picture(&dir, "two.png"));
    let mut p = line();
    p.write("too close? ");
    assert_eq!(p.ctrl('v'), Action::PasteImage);
    p.app.add_image(one.clone(), p.now);
    p.app.paste(&format!("'{}'", two.display()), p.now);
    p.has("too close? [Image #1] [Image #2]");
    let (text, _, with) = sent(p.key(KeyCode::Enter));
    assert_eq!(text, "too close? [Image #1] [Image #2]");
    let with = with.unwrap();
    assert_eq!(with.to, "s-assistant");
    assert_eq!(with.images, [(1, one), (2, two)]);
    assert!(p.page().words.field.is_empty());
    // The prompt for a new session got none of it.
    p.has("on its way");
}

#[test]
fn a_picture_whose_tag_was_deleted_does_not_go() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = line();
    p.app.add_image(picture(&dir, "one.png"), p.now);
    p.ctrl('u');
    p.write("never mind");
    assert_eq!(sent(p.key(KeyCode::Enter)).2, None);
}

#[test]
fn what_is_missing_of_a_request_takes_a_picture_too() {
    let dir = tempfile::tempdir().unwrap();
    let one = picture(&dir, "one.png");
    let mut p = line();
    at_spot(&mut p, Spot::Request(8));
    p.key(KeyCode::Enter);
    at_spot(&mut p, Spot::Tell(8));
    p.app.add_image(one.clone(), p.now);
    p.has("✎ [Image #1]");
    let with = sent(p.key(KeyCode::Enter)).2.unwrap();
    assert_eq!(with.images, [(1, one)]);
}

#[test]
fn words_whose_picture_did_not_go_stay_with_it_and_say_why() {
    let dir = tempfile::tempdir().unwrap();
    let one = picture(&dir, "one.png");
    let mut p = line();
    p.write("look ");
    p.app.add_image(one.clone(), p.now);
    let (_, id, _) = sent(p.key(KeyCode::Enter));
    let why = "the picture can't go there: its machine can't take uploads";
    p.app
        .said_sent("l1", &id, Err(NotSent(why.into()).into()), p.now);
    p.has("Not sent: the picture can't go there: its machine can't take uploads.");
    p.has("look [Image #1]");
    let (_, again, with) = sent(p.key(KeyCode::Enter));
    assert_eq!(again, id);
    assert_eq!(with.unwrap().images, [(1, one)]);
}

/// The server keeps a message once by its id, so it has to get the same words again: with the same paths.
#[test]
fn words_that_may_have_arrived_go_again_as_they_went() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = line();
    p.app.add_image(picture(&dir, "one.png"), p.now);
    let (_, id, _) = sent(p.key(KeyCode::Enter));
    let wrote = "[Image #1: .pooltime-uploads/picture-1.png]";
    p.app.said_wrote("l1", &id, wrote.into());
    p.app
        .said_sent("l1", &id, Err(anyhow::anyhow!("no route")), p.now);
    let (_, again, with) = sent(p.key(KeyCode::Enter));
    assert_eq!(again, id);
    assert_eq!(with.unwrap().wrote.as_deref(), Some(wrote));
}

#[test]
fn pictures_of_words_that_come_back_keep_apart_from_those_pasted_since() {
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (picture(&dir, "one.png"), picture(&dir, "two.png"));
    let mut p = line();
    p.app.add_image(one.clone(), p.now);
    let (_, id, _) = sent(p.key(KeyCode::Enter));
    p.app.add_image(two.clone(), p.now);
    p.app
        .said_sent("l1", &id, Err(anyhow::anyhow!("no route")), p.now);
    let (text, _, with) = sent(p.key(KeyCode::Enter));
    // The one that came back stands first, before what was pasted since.
    assert_eq!(text, "[Image #2]\n[Image #1]");
    assert_eq!(with.unwrap().images, [(1, two), (2, one)]);
}

#[test]
fn without_the_assistants_session_the_words_stay() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = line();
    p.app.add_image(picture(&dir, "one.png"), p.now);
    let mut gone = fleet();
    gone.sessions.remove(0);
    p.app.set_snapshot(gone);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("Not sent: the assistant's session isn't there to take a picture.");
    p.has("[Image #1]");
}

#[test]
fn an_own_words_answer_says_that_it_takes_no_picture_yet() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("12 days");
    p.app.add_image(picture(&dir, "one.png"), p.now);
    p.screen();
    p.has("no picture in this answer yet");
    p.hasnt("[Image");
    p.has("4 ✎ 12 days");
}
