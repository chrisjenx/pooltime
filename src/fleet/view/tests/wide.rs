//! Characters two columns wide, and those of no width, in the rows and in what is typed.

use unicode_width::UnicodeWidthStr;

use super::*;
use crate::fleet::view::input::Input;
use crate::fleet::view::model::wrap;
use crate::fleet::view::ui::input_room;

const CHINESE: &str = "修复结账流程的重试逻辑";

fn named(name: &str, text: &str) -> App {
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.set_snapshot(Snapshot {
        machines: vec![machine("mini-1", "mini-1.local", true)],
        sessions: vec![
            sess("mini-1", name, SessionState::Working, 7200, text),
            sess("mini-1", "plain", SessionState::Working, 7200, "Running"),
        ],
        ..Default::default()
    });
    a
}

/// The columns at which `text` stands on the screen, one for each row that has it.
fn columns_of(a: &App, w: u16, text: &str) -> Vec<u16> {
    let buf = rendered(a, w, 24);
    let row = |y: u16| {
        let cells = (0..w).map(|x| buf[(x, y)].symbol());
        let mut at = None;
        for x in 0..w {
            let rest: String = cells.clone().skip(x.into()).collect();
            if rest.starts_with(text) {
                at = Some(x);
            }
        }
        at
    };
    (0..24).filter_map(row).collect()
}

#[test]
fn the_columns_of_a_row_stay_in_line_whatever_is_in_its_name_and_text() {
    let long = "正在运行测试：支付模块的重试逻辑，以及订单状态同步的所有边界情况".repeat(3);
    for name in [
        CHINESE,
        "🚀 launch page 👩‍💻",
        "⚠️ alert",
        "tabs\tand\x1b[31mred",
        "café",
    ] {
        for text in ["", "🚀 done", &long] {
            let a = named(name, text);
            for w in [60, 80, 120, 200] {
                for cell in ["mini-1 ", " 2h"] {
                    let at = columns_of(&a, w, cell);
                    assert_eq!(at.len(), 2, "{name:?} {text:?} at {w}: {cell:?} in {at:?}");
                    assert_eq!(at[0], at[1], "{name:?} {text:?} at {w}: {cell:?}");
                }
            }
        }
    }
}

#[test]
fn a_reply_and_a_prompt_wrap_at_the_columns_that_their_characters_take() {
    let text = CHINESE.repeat(9);
    for w in [40, 80, 81] {
        let mut a = named("one", "");
        a.width = w;
        a.paste(&text, Instant::now());
        let shown: String = screen(&a, w, 30).split_whitespace().collect();
        let shown = shown.replace('❯', "");
        assert!(shown.contains(&text), "{w}: {shown}");
        let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
        let mut a = named("one", "");
        a.width = w;
        a.handle_key(space, Instant::now());
        a.paste(&text, Instant::now());
        let shown = screen(&a, w, 30).replace(['│', '❯'], "");
        let shown: String = shown.split_whitespace().collect();
        assert!(shown.contains(&text), "{w}: {shown}");
    }
}

#[test]
fn the_cursor_stands_where_the_next_character_goes() {
    let mut a = named("one", "");
    a.width = 60;
    a.paste("é 修复 x", Instant::now());
    let mut t = Terminal::new(TestBackend::new(60, 24)).unwrap();
    t.draw(|f| {
        render(f, &a, Instant::now(), NOW);
    })
    .unwrap();
    assert_eq!(t.get_cursor_position().unwrap().x, 2 + 8);
}

#[test]
fn up_and_down_keep_the_column_over_wide_characters() {
    let mut i = Input::default();
    i.set("abcdef\n修复结账");
    // After 修复: four columns.
    i.cursor = 7 + 2;
    assert!(i.up(40));
    assert_eq!(i.cursor, 4);
    assert!(i.down(40));
    assert_eq!(i.cursor, 7 + 2);
    // Column 3 is in the middle of 复.
    i.cursor = 3;
    assert!(i.down(40));
    assert_eq!(i.cursor, 7 + 1);
}

#[test]
fn no_row_of_a_field_is_wider_than_its_room() {
    let texts = [
        "修复 结账流程的重试逻辑 and some words",
        "🚀🚀🚀🚀 ⚠️⚠️⚠️⚠️",
        "👩‍💻👩‍💻 x",
    ];
    for text in texts {
        for w in 1..30 {
            let mut i = Input::default();
            i.set(text);
            let room = input_room(w);
            let chars: Vec<char> = text.chars().collect();
            let rows = i.rows(room);
            for (a, b) in &rows {
                let row: String = chars[*a..*b].iter().collect();
                assert!(row.width() <= room.max(2), "{text} in {room}: {row:?}");
            }
            let all: usize = rows.iter().map(|(a, b)| b - a).sum();
            assert_eq!(all, chars.len(), "{text} in {room}");
        }
        assert!(!wrap(text, 9).iter().any(|l| l.width() > 9));
    }
}

#[test]
fn a_long_name_shows_the_part_that_is_being_changed() {
    let name = "A very long session name that goes on about the migration of the orders table";
    for name in [name.to_owned(), CHINESE.repeat(6)] {
        let mut a = named(&name, "");
        let now = Instant::now();
        a.select(&RowId::session(format!("mini-1-{name}")));
        a.handle_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            now,
        );
        let n = name.chars().count();
        for at in 0..=n {
            let (_, field) = a.renaming.as_mut().unwrap();
            field.cursor = at;
            let (text, col) = field.in_line(50);
            assert!(text.width() <= 50, "{at}: {text}");
            // What is left and right of the cursor is what is there in the name.
            let mut before = String::new();
            for c in text.chars() {
                if before.width() >= col {
                    break;
                }
                before.push(c);
            }
            let typed: String = name.chars().take(at).collect();
            assert!(
                typed.ends_with(before.trim_start_matches('…')),
                "{at}: {text}"
            );
            let next: String = text[before.len()..].chars().take(1).collect();
            let want: String = name.chars().skip(at).take(1).collect();
            assert!(
                next == want || (at == n && next.is_empty()),
                "{at}: {text} {next}"
            );
        }
        // And on the screen, with the cursor there.
        a.renaming.as_mut().unwrap().1.home();
        let first: String = name.chars().take(8).collect();
        assert!(screen(&a, 120, 24)
            .replace(' ', "")
            .contains(&first.replace(' ', "")));
    }
}
