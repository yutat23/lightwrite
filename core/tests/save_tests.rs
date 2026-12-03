use std::fs;

use lightwrite_core::encoding::encode_all;
use lightwrite_core::save::{encode_to_vec, save_file, unencodable_count, SaveError, SaveOptions};
use lightwrite_core::{load_file, AddStore, LineEnding, PieceTable, TextEncoding};

fn opts(encoding: TextEncoding, bom: bool, line_ending: LineEnding) -> SaveOptions {
    SaveOptions::new(encoding, bom, line_ending)
}

/// A table whose pieces split the text at many places, including inside lines.
fn fragmented(text: &str) -> PieceTable {
    let mut t = PieceTable::new();
    let mut store = AddStore::new();
    // Inserting from the end at offset 0 keeps every character in its own piece.
    for c in text.chars().rev() {
        t.insert(&c.to_string(), 0, &mut store);
    }
    assert_eq!(t.string(), text);
    t
}

#[test]
fn line_endings_and_bom() {
    let t = PieceTable::from_string("a\nb\n\nc");
    assert_eq!(encode_to_vec(&t, &opts(TextEncoding::Utf8, false, LineEnding::Lf)).0, b"a\nb\n\nc");
    assert_eq!(encode_to_vec(&t, &opts(TextEncoding::Utf8, false, LineEnding::Crlf)).0, b"a\r\nb\r\n\r\nc");
    assert_eq!(encode_to_vec(&t, &opts(TextEncoding::Utf8, false, LineEnding::Cr)).0, b"a\rb\r\rc");
    assert_eq!(encode_to_vec(&t, &opts(TextEncoding::Utf8, true, LineEnding::Lf)).0, b"\xEF\xBB\xBFa\nb\n\nc");
    let (le, _) = encode_to_vec(&t, &opts(TextEncoding::Utf16Le, true, LineEnding::Crlf));
    assert_eq!(&le[..6], b"\xFF\xFEa\0\r\0");
    let (be, _) = encode_to_vec(&t, &opts(TextEncoding::Utf16Be, true, LineEnding::Lf));
    assert_eq!(&be[..6], b"\xFE\xFF\0a\0\n");
    // No BOM for encodings without one.
    assert_eq!(encode_to_vec(&t, &opts(TextEncoding::ShiftJis, true, LineEnding::Lf)).0, b"a\nb\n\nc");
}

#[test]
fn legacy_encodings_match_the_encoder_regardless_of_pieces() {
    let text = "保存テスト\n二行目 ＼ \\ ~ ｱｲｳ\n漢\\字\n";
    for enc in [TextEncoding::ShiftJis, TextEncoding::EucJp, TextEncoding::Iso2022Jp] {
        let crlf = text.replace('\n', "\r\n");
        let expected = encode_all(enc, &crlf);
        let o = opts(enc, false, LineEnding::Crlf);
        assert_eq!(encode_to_vec(&PieceTable::from_string(text), &o), expected, "{enc:?}");
        assert_eq!(encode_to_vec(&fragmented(text), &o), expected, "{enc:?} with many pieces");
    }
    // ISO-2022-JP: a backslash after kanji goes back to ASCII, not JIS X 0208.
    let (jis, errors) = encode_to_vec(&PieceTable::from_string("漢\\"), &opts(TextEncoding::Iso2022Jp, false, LineEnding::Lf));
    assert_eq!(errors, 0);
    assert_eq!(jis, b"\x1b$B4A\x1b(B\\");
}

#[test]
fn unencodable_characters() {
    let t = PieceTable::from_string("a😀b€");
    assert_eq!(unencodable_count(&t, TextEncoding::ShiftJis), 2);
    assert_eq!(unencodable_count(&t, TextEncoding::Windows1252), 1);
    assert_eq!(unencodable_count(&t, TextEncoding::Utf16Le), 0);
    let (bytes, errors) = encode_to_vec(&t, &opts(TextEncoding::ShiftJis, false, LineEnding::Lf));
    assert_eq!((bytes.as_slice(), errors), (&b"a?b?"[..], 2));
}

#[test]
fn save_replaces_the_file_safely() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.txt");
    fs::write(&path, b"old").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    }

    let t = PieceTable::from_string("新しい\n内容");
    save_file(&t, &path, &opts(TextEncoding::ShiftJis, false, LineEnding::Crlf)).unwrap();
    let loaded = load_file(&path).unwrap();
    assert_eq!(loaded.encoding, TextEncoding::ShiftJis);
    assert_eq!(loaded.line_ending, LineEnding::Crlf);
    assert_eq!(loaded.buffer.as_bytes(), "新しい\n内容".as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640, "mode kept");
    }

    // Unencodable text fails without touching the file.
    let before = fs::read(&path).unwrap();
    let bad = PieceTable::from_string("😀");
    match save_file(&bad, &path, &opts(TextEncoding::ShiftJis, false, LineEnding::Lf)) {
        Err(SaveError::Unencodable { count: 1, encoding: TextEncoding::ShiftJis }) => {}
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    let mut lossy = opts(TextEncoding::ShiftJis, false, LineEnding::Lf);
    lossy.allow_lossy = true;
    save_file(&bad, &path, &lossy).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"?");

    // A new file, and no temporary files left behind.
    let new_path = dir.path().join("new.txt");
    save_file(&t, &new_path, &opts(TextEncoding::Utf8, true, LineEnding::Lf)).unwrap();
    assert_eq!(fs::read(&new_path).unwrap(), "\u{FEFF}新しい\n内容".as_bytes());
    let mut names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["doc.txt", "new.txt"]);

    // A missing folder is an error, not a panic.
    assert!(matches!(
        save_file(&t, dir.path().join("missing/x.txt"), &opts(TextEncoding::Utf8, false, LineEnding::Lf)),
        Err(SaveError::Io(_))
    ));
}

#[cfg(unix)]
#[test]
fn save_through_a_symlink_keeps_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt");
    let link = dir.path().join("link.txt");
    fs::write(&real, b"old").unwrap();
    std::os::unix::fs::symlink("real.txt", &link).unwrap();
    save_file(&PieceTable::from_string("new"), &link, &opts(TextEncoding::Utf8, false, LineEnding::Lf)).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&real).unwrap(), b"new");
}

#[test]
fn large_save_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.txt");
    let text = "行テキスト0123456789\n".repeat(200_000);
    let t = PieceTable::from_string(&text);
    save_file(&t, &path, &opts(TextEncoding::EucJp, false, LineEnding::Crlf)).unwrap();
    let loaded = load_file(&path).unwrap();
    assert_eq!(loaded.encoding, TextEncoding::EucJp);
    assert_eq!(loaded.buffer.as_bytes(), text.as_bytes());
}

#[test]
fn lossy_iso2022jp_reads_back() {
    let t = PieceTable::from_string("漢字😀漢");
    let mut o = opts(TextEncoding::Iso2022Jp, false, LineEnding::Lf);
    o.allow_lossy = true;
    let (bytes, errors) = encode_to_vec(&t, &o);
    assert_eq!(errors, 1);
    let back = lightwrite_core::encoding::decode_all(TextEncoding::Iso2022Jp, &bytes).unwrap();
    assert_eq!((String::from_utf8(back.0).unwrap(), back.1), ("漢字?漢".to_string(), 0));
}

#[cfg(unix)]
#[test]
fn unix_metadata_links_and_chains() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let utf8 = opts(TextEncoding::Utf8, false, LineEnding::Lf);

    // A private file stays private.
    let private = d.join("private.txt");
    fs::write(&private, b"old").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    save_file(&PieceTable::from_string("secret"), &private, &utf8).unwrap();
    assert_eq!(fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o600);

    // Hard links are kept: the file is overwritten in place.
    let a = d.join("a.txt");
    let b = d.join("b.txt");
    fs::write(&a, b"old old old").unwrap();
    fs::hard_link(&a, &b).unwrap();
    let ino = fs::metadata(&a).unwrap().ino();
    save_file(&PieceTable::from_string("new"), &a, &utf8).unwrap();
    assert_eq!(fs::read(&b).unwrap(), b"new");
    assert_eq!(fs::metadata(&a).unwrap().ino(), ino);

    // A dangling chain is followed to its end; a loop is an error.
    symlink("mid", d.join("first")).unwrap();
    symlink("end.txt", d.join("mid")).unwrap();
    save_file(&PieceTable::from_string("x"), d.join("first"), &utf8).unwrap();
    assert_eq!(fs::read(d.join("end.txt")).unwrap(), b"x");
    assert!(fs::symlink_metadata(d.join("mid")).unwrap().file_type().is_symlink());
    symlink("loop2", d.join("loop1")).unwrap();
    symlink("loop1", d.join("loop2")).unwrap();
    assert!(save_file(&PieceTable::from_string("x"), d.join("loop1"), &utf8).is_err());
    assert!(fs::symlink_metadata(d.join("loop2")).unwrap().file_type().is_symlink());

    // A NUL in the path is rejected.
    use std::os::unix::ffi::OsStrExt;
    let bad = d.join(std::ffi::OsStr::from_bytes(b"a.txt\0x"));
    assert!(save_file(&PieceTable::from_string("x"), bad, &utf8).is_err());
    assert_eq!(fs::read(&a).unwrap(), b"new");

    // Nothing left behind.
    let leftovers: Vec<_> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("lightwrite"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_extended_attributes_survive() {
    use std::ffi::CString;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tagged.txt");
    fs::write(&path, b"old").unwrap();
    let (p, name) = (CString::new(path.to_str().unwrap()).unwrap(), CString::new("com.example.test").unwrap());
    // SAFETY: valid C strings and buffer.
    unsafe { assert_eq!(libc::setxattr(p.as_ptr(), name.as_ptr(), b"v".as_ptr().cast(), 1, 0, 0), 0) };
    save_file(&PieceTable::from_string("new"), &path, &opts(TextEncoding::Utf8, false, LineEnding::Lf)).unwrap();
    let mut buf = [0u8; 8];
    // SAFETY: as above.
    let n = unsafe { libc::getxattr(p.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
    assert_eq!(n, 1);
    assert_eq!(fs::read(&path).unwrap(), b"new");
}
