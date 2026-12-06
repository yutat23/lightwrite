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
    use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt, PermissionsExt};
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

    // FIFOs and other special files are refused without blocking.
    let fifo = d.join("fifo");
    let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    assert!(save_file(&PieceTable::from_string("x"), &fifo, &utf8).is_err());
    assert!(fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());

    // A name as long as the file system allows still saves (the staging name is short).
    let long = d.join(format!("{}.txt", "n".repeat(250)));
    save_file(&PieceTable::from_string("long"), &long, &utf8).unwrap();
    save_file(&PieceTable::from_string("longer"), &long, &utf8).unwrap();
    assert_eq!(fs::read(&long).unwrap(), b"longer");

    // Nothing left behind.
    let leftovers: Vec<_> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".lw-"))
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

#[cfg(windows)]
#[test]
fn windows_replace_keeps_attributes_and_waits_for_sharing() {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::time::Duration;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.txt");
    let utf8 = opts(TextEncoding::Utf8, false, LineEnding::Crlf);
    let no_leftovers = || {
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["doc.txt"], "only the document remains");
    };

    // Attributes of the original carry over.
    fs::OpenOptions::new().write(true).create_new(true).attributes(FILE_ATTRIBUTE_HIDDEN).open(&path).unwrap();
    save_file(&PieceTable::from_string("one\ntwo"), &path, &utf8).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"one\r\ntwo");
    assert_ne!(fs::metadata(&path).unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN, 0);
    no_leftovers();

    // Another process holding the file without sharing: the save waits and then succeeds.
    let holder = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(holder);
    });
    save_file(&PieceTable::from_string("three"), &path, &utf8).unwrap();
    release.join().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"three");
    no_leftovers();

    // Held for good: the save fails and the original is untouched.
    let holder = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    assert!(matches!(save_file(&PieceTable::from_string("four"), &path, &utf8), Err(SaveError::Io(_))));
    drop(holder);
    assert_eq!(fs::read(&path).unwrap(), b"three");
    no_leftovers();

    // Paths longer than MAX_PATH work (the Win32 calls get `\\?\` paths).
    let deep = dir.path().join("d".repeat(120)).join("e".repeat(120));
    fs::create_dir_all(&deep).unwrap();
    let long = deep.join(format!("{}.txt", "f".repeat(100)));
    assert!(long.as_os_str().len() > 300);
    save_file(&PieceTable::from_string("long"), &long, &utf8).unwrap();
    save_file(&PieceTable::from_string("longer"), &long, &utf8).unwrap();
    assert_eq!(fs::read(&long).unwrap(), b"longer");
    fs::remove_dir_all(dir.path().join("d".repeat(120))).unwrap();

    // Read-only: fails, original untouched.
    let mut perm = fs::metadata(&path).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&path, perm.clone()).unwrap();
    assert!(save_file(&PieceTable::from_string("five"), &path, &utf8).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"three");
    no_leftovers();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&path, perm).unwrap();
}
