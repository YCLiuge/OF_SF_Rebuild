use super::clean_native;

#[test]
fn submit_at_caret_preserves_both_sides() {
    for submit in ["\n", "\r", "\r\n"] {
        for caret in ["", "\u{200b}", "\u{feff}"] {
            let input = format!("在这里{caret}{submit}我要加几个字");
            assert_eq!(clean_native(input).as_deref(), Some("在这里我要加几个字"));
        }
        let input = format!("{}{}{}", "字".repeat(90), submit, "🙂".repeat(45));
        assert!(clean_native(format!("{input}字")).is_none());
        let expected = input.replace(submit, "");
        assert_eq!(clean_native(input), Some(expected));
    }
}

#[test]
fn submit_still_checks_the_joined_message() {
    for input in [
        "甲\n乙\n丙",
        "甲\r\n乙\r丙",
        "甲\n\n乙",
        "甲\t乙",
        "甲\r\0乙",
        "login_\ntoken=test",
        "OF\u{200b}\rT_test",
    ] {
        assert!(clean_native(input.into()).is_none());
    }
    assert_eq!(
        clean_native("  <b>e\n\u{301}</b> ".into()).as_deref(),
        Some("＜b＞é＜/b＞")
    );
    assert_eq!(clean_native("\u{200b}\r\n".into()).as_deref(), Some(""));
}
