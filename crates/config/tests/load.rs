//! Each refusal of `config::load`, on files written to a temp directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use config::ConfigError;

#[path = "support/setup.rs"]
mod setup;

const TOKEN: &str = "made-up-token-4f9a";
const PLAYER_TOKEN: &str = "made-up-player-token-77c1";
const SLSKD_KEY: &str = "made-up-slskd-key-2b8e";
const SECRETS: [&str; 3] = [TOKEN, PLAYER_TOKEN, SLSKD_KEY];

/// Writes `contents` as `config.toml` with `mode` in a fresh directory named for the test.
fn write(test: &str, contents: &str, mode: u32) -> PathBuf {
    let dir = setup::fresh_dir("config", test);
    let path = dir.join("config.toml");
    fs::write(&path, contents).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    path
}

fn valid() -> String {
    format!(
        "discogs_token = \"{TOKEN}\"\nplayer_token = \"{PLAYER_TOKEN}\"\n\
         data_dir = \"/Users/someone/data\"\n"
    )
}

const SLSKD: &str = "[slskd]\nurl = \"http://127.0.0.1:5030\"\n\
                     downloads_dir = \"/Users/someone/soulseek/downloads\"\n";
const STAGING: &str = "[staging]\ndir = \"/Users/someone/mnt/music/staging\"\n";

/// A valid file with the downloads tables.
fn with_downloads() -> String {
    format!("{}{}api_key = \"{SLSKD_KEY}\"\n{STAGING}", valid(), SLSKD)
}

/// Loads and returns the error's message, checking it names the file and leaks no token.
fn refusal(path: &Path) -> (ConfigError, String) {
    let error = config::load(path).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
    for secret in SECRETS {
        assert!(!message.contains(secret), "{message}");
        assert!(!format!("{error:?}").contains(secret), "{error:?}");
    }
    (error, message)
}

#[test]
fn reads_a_valid_file() {
    let path = write("valid", &valid(), 0o600);
    let config = config::load(&path).unwrap();
    assert_eq!(config.discogs_token.secret(), TOKEN);
    assert_eq!(config.player_token.secret(), PLAYER_TOKEN);
    assert_eq!(config.data_dir, PathBuf::from("/Users/someone/data"));
    assert_eq!(config.path, path);
    assert!(config.downloads.is_none());
    assert!(!format!("{config:?}").contains(TOKEN));
}

#[test]
fn reads_the_downloads_tables() {
    let path = write("downloads", &with_downloads(), 0o600);
    let config = config::load(&path).unwrap();
    let downloads = config.downloads.as_ref().unwrap();
    assert_eq!(downloads.slskd_url, "http://127.0.0.1:5030");
    assert_eq!(downloads.slskd_api_key.secret(), SLSKD_KEY);
    assert_eq!(
        downloads.slskd_downloads_dir,
        PathBuf::from("/Users/someone/soulseek/downloads")
    );
    assert_eq!(
        downloads.staging_dir,
        PathBuf::from("/Users/someone/mnt/music/staging")
    );
    // The pacing's defaults (docs/downloads.md, Downloading).
    assert_eq!(downloads.stall_after, Duration::from_mins(30));
    assert_eq!(
        downloads.search_again_after,
        [30, 60, 120, 240].map(Duration::from_mins)
    );
    assert_eq!(downloads.searches_per_hour, 30);
    let debug = format!("{config:?}");
    for secret in SECRETS {
        assert!(!debug.contains(secret), "{debug}");
    }
    assert!(debug.contains("***"), "{debug}");
}

/// A valid file whose `[slskd]` table also holds `pacing`.
fn with_pacing(pacing: &str) -> String {
    format!(
        "{}{}api_key = \"{SLSKD_KEY}\"\n{pacing}\n{STAGING}",
        valid(),
        SLSKD
    )
}

#[test]
fn reads_the_downloads_pacing() {
    let text =
        with_pacing("stall_minutes = 10\nsearch_again_minutes = [5, 15]\nsearches_per_hour = 12");
    let path = write("pacing", &text, 0o600);
    let config = config::load(&path).unwrap();
    let downloads = config.downloads.as_ref().unwrap();
    assert_eq!(downloads.stall_after, Duration::from_mins(10));
    assert_eq!(
        downloads.search_again_after,
        [5, 15].map(Duration::from_mins)
    );
    assert_eq!(downloads.searches_per_hour, 12);
    // An empty list gives up at the first dropped peer.
    let path = write(
        "pacing_none",
        &with_pacing("search_again_minutes = []"),
        0o600,
    );
    let config = config::load(&path).unwrap();
    assert_eq!(
        config.downloads.unwrap().search_again_after,
        Vec::<Duration>::new()
    );
}

#[test]
fn refuses_pacing_that_is_not_whole_numbers_from_1() {
    for (name, pacing, key) in [
        ("stall_zero", "stall_minutes = 0", "slskd.stall_minutes"),
        (
            "stall_text",
            "stall_minutes = \"30\"",
            "slskd.stall_minutes",
        ),
        (
            "cap_negative",
            "searches_per_hour = -1",
            "slskd.searches_per_hour",
        ),
        (
            "again_number",
            "search_again_minutes = 30",
            "slskd.search_again_minutes",
        ),
        (
            "again_zero",
            "search_again_minutes = [30, 0]",
            "slskd.search_again_minutes",
        ),
        (
            "again_text",
            "search_again_minutes = [\"30\"]",
            "slskd.search_again_minutes",
        ),
    ] {
        let path = write(&format!("pacing_{name}"), &with_pacing(pacing), 0o600);
        let (error, message) = refusal(&path);
        assert!(
            matches!(
                error,
                ConfigError::NotACount { .. } | ConfigError::NotAList { .. }
            ),
            "{name}: {error:?}"
        );
        assert!(message.contains(&format!("`{key}`")), "{name}: {message}");
    }
}

#[test]
fn refuses_one_downloads_table_without_the_other() {
    let slskd = format!("{}{SLSKD}api_key = \"{SLSKD_KEY}\"\n", valid());
    let staging = format!("{}{STAGING}", valid());
    for (name, text, missing) in [
        ("only_slskd", slskd, "staging"),
        ("only_staging", staging, "slskd"),
    ] {
        let path = write(name, &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(
            matches!(error, ConfigError::HalfConfigured { .. }),
            "{name}: {error:?}"
        );
        assert!(
            message.contains(&format!("[{missing}]")),
            "{name}: {message}"
        );
    }
}

#[test]
fn refuses_each_missing_key_in_the_tables() {
    for key in ["url", "api_key", "downloads_dir", "dir"] {
        let text: String = with_downloads()
            .lines()
            .filter(|line| !line.starts_with(&format!("{key} =")))
            .fold(String::new(), |text, line| text + line + "\n");
        let path = write(&format!("missing_table_{key}"), &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(
            matches!(error, ConfigError::MissingKey { .. }),
            "{key}: {error:?}"
        );
        let table = if key == "dir" { "staging" } else { "slskd" };
        assert!(message.contains(&format!("`{table}.{key}`")), "{message}");
    }
}

#[test]
fn refuses_an_unknown_key_in_a_table() {
    let text = format!("{}minutes = \"5\"\n", with_downloads());
    let path = write("unknown_in_table", &text, 0o600);
    let (error, message) = refusal(&path);
    assert!(matches!(error, ConfigError::UnknownKey { .. }), "{error:?}");
    assert!(message.contains("`staging.minutes`"), "{message}");
}

#[test]
fn refuses_downloads_values_of_the_wrong_shape() {
    let base = valid();
    let key = format!("api_key = \"{SLSKD_KEY}\"\n");
    let cases = [
        (
            "slskd_not_a_table",
            format!("slskd = \"x\"\n{base}{STAGING}"),
            "slskd",
        ),
        (
            "key_not_a_string",
            format!("{base}{SLSKD}api_key = 5\n{STAGING}"),
            "slskd.api_key",
        ),
        (
            "url_not_http",
            format!(
                "{base}[slskd]\nurl = \"127.0.0.1:5030\"\n{key}\
                 downloads_dir = \"/d\"\n{STAGING}"
            ),
            "slskd.url",
        ),
        (
            "relative_downloads",
            format!(
                "{base}[slskd]\nurl = \"http://127.0.0.1:5030\"\n{key}\
                 downloads_dir = \"downloads\"\n{STAGING}"
            ),
            "slskd.downloads_dir",
        ),
        (
            "relative_staging",
            format!("{base}{SLSKD}{key}[staging]\ndir = \"staging\"\n"),
            "staging.dir",
        ),
    ];
    for (name, text, key) in cases {
        let path = write(name, &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(message.contains(&format!("`{key}`")), "{name}: {message}");
        assert!(
            matches!(
                (name, &error),
                ("slskd_not_a_table", ConfigError::NotATable { .. })
                    | ("key_not_a_string", ConfigError::NotAString { .. })
                    | ("url_not_http", ConfigError::NotAUrl { .. })
                    | (
                        "relative_downloads" | "relative_staging",
                        ConfigError::NotAbsolute { .. }
                    )
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn refuses_a_file_group_or_others_can_read() {
    for mode in [0o640, 0o604, 0o644, 0o620] {
        let path = write(&format!("mode_{mode:o}"), &valid(), mode);
        let (error, message) = refusal(&path);
        assert!(matches!(error, ConfigError::Permissions { .. }), "{mode:o}");
        assert!(message.contains("chmod 600"), "{message}");
    }
}

#[test]
fn refuses_a_missing_file() {
    let path = write("missing", "", 0o600).with_file_name("absent.toml");
    let (error, _) = refusal(&path);
    assert!(matches!(error, ConfigError::Read { .. }));
}

#[test]
fn refuses_each_missing_key() {
    for key in ["discogs_token", "player_token", "data_dir"] {
        let text: String = valid()
            .lines()
            .filter(|line| !line.starts_with(key))
            .fold(String::new(), |text, line| text + line + "\n");
        let path = write(&format!("missing_{key}"), &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(matches!(error, ConfigError::MissingKey { .. }), "{key}");
        assert!(message.contains(key), "{message}");
    }
}

#[test]
fn refuses_an_unknown_key_without_printing_its_value() {
    // A misspelled token key holds the token, so the message names the key only.
    let text = valid().replace("discogs_token", "discogs_tokn");
    let path = write("unknown", &text, 0o600);
    let (error, message) = refusal(&path);
    assert!(matches!(error, ConfigError::UnknownKey { .. }));
    assert!(message.contains("discogs_tokn"), "{message}");
}

#[test]
fn refuses_bad_toml_without_quoting_the_line() {
    let text = format!("data_dir = \"/Users/someone/data\"\ndiscogs_token = \"{TOKEN}\n");
    let path = write("syntax", &text, 0o600);
    let (error, message) = refusal(&path);
    assert!(
        matches!(error, ConfigError::Syntax { line: 2, .. }),
        "{error:?}"
    );
    assert!(message.contains(":2:"), "{message}");
}

#[test]
fn refuses_values_of_the_wrong_shape() {
    let cases = [
        (
            "not_a_string",
            "discogs_token = 12345\nplayer_token = \"p\"\ndata_dir = \"/d\"\n",
            "discogs_token",
        ),
        (
            "empty",
            "discogs_token = \"\"\nplayer_token = \"p\"\ndata_dir = \"/d\"\n",
            "discogs_token",
        ),
        (
            "relative",
            "discogs_token = \"t\"\nplayer_token = \"p\"\ndata_dir = \"data\"\n",
            "data_dir",
        ),
    ];
    for (name, text, key) in cases {
        let path = write(name, text, 0o600);
        let (error, message) = refusal(&path);
        assert!(message.contains(key), "{name}: {message}");
        assert!(
            matches!(
                (name, &error),
                ("not_a_string", ConfigError::NotAString { .. })
                    | ("empty", ConfigError::Empty { .. })
                    | ("relative", ConfigError::NotAbsolute { .. })
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn reads_the_api_port_or_its_default() {
    let path = write("port_default", &valid(), 0o600);
    // 7878 is the documented default (ADR 0008), which the player's Settings suggest.
    assert_eq!(config::load(&path).unwrap().api_port, 7878);
    let path = write("port_set", &format!("api_port = 8123\n{}", valid()), 0o600);
    assert_eq!(config::load(&path).unwrap().api_port, 8123);
    // Any free port, for the tests that run `serve`.
    let path = write("port_any", &format!("api_port = 0\n{}", valid()), 0o600);
    assert_eq!(config::load(&path).unwrap().api_port, 0);
}

#[test]
fn refuses_a_port_out_of_range_or_not_a_number() {
    for (name, value) in [("high", "65536"), ("negative", "-1"), ("text", "\"80\"")] {
        let path = write(
            &format!("port_{name}"),
            &format!("api_port = {value}\n{}", valid()),
            0o600,
        );
        let (error, message) = refusal(&path);
        assert!(
            matches!(error, ConfigError::NotAPort { .. }),
            "{name}: {error:?}"
        );
        assert!(message.contains("`api_port`"), "{message}");
    }
}

const DUMPS: &str = "[dumps]\ndir = \"/Users/someone/mnt/music/discogs\"\n";

#[test]
fn reads_the_dumps_table_with_monthly_off_when_absent() {
    let path = write("dumps", &format!("{}{DUMPS}", valid()), 0o600);
    let dumps = config::load(&path).unwrap().dumps.unwrap();
    assert_eq!(dumps.dir, PathBuf::from("/Users/someone/mnt/music/discogs"));
    assert!(!dumps.monthly);
    let path = write(
        "dumps_monthly",
        &format!("{}{DUMPS}monthly = true\n", valid()),
        0o600,
    );
    assert!(config::load(&path).unwrap().dumps.unwrap().monthly);
    let path = write("no_dumps", &valid(), 0o600);
    assert!(config::load(&path).unwrap().dumps.is_none());
}

#[test]
fn refuses_dumps_values_of_the_wrong_shape() {
    let base = valid();
    let cases = [
        ("dumps_not_a_table", format!("dumps = 1\n{base}"), "dumps"),
        (
            "dumps_no_dir",
            format!("{base}[dumps]\nmonthly = true\n"),
            "dumps.dir",
        ),
        (
            "dumps_relative",
            format!("{base}[dumps]\ndir = \"discogs\"\n"),
            "dumps.dir",
        ),
        (
            "monthly_not_a_bool",
            format!("{base}{DUMPS}monthly = \"yes\"\n"),
            "dumps.monthly",
        ),
        (
            "dumps_unknown",
            format!("{base}{DUMPS}montly = true\n"),
            "dumps.montly",
        ),
    ];
    for (name, text, key) in cases {
        let path = write(name, &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(message.contains(&format!("`{key}`")), "{name}: {message}");
        assert!(
            matches!(
                (name, &error),
                ("dumps_not_a_table", ConfigError::NotATable { .. })
                    | ("dumps_no_dir", ConfigError::MissingKey { .. })
                    | ("dumps_relative", ConfigError::NotAbsolute { .. })
                    | ("monthly_not_a_bool", ConfigError::NotABool { .. })
                    | ("dumps_unknown", ConfigError::UnknownKey { .. })
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn reads_the_community_weight_or_its_default() {
    let path = write("weight_default", &valid(), 0o600);
    // 1 is the documented default (ADR 0032).
    assert_eq!(config::load(&path).unwrap().community_weight, 1.0);
    for (name, value, weight) in [
        ("weight_set", "0.5", 0.5),
        ("weight_off", "0", 0.0),
        ("weight_whole", "2", 2.0),
        ("weight_most", "10", 10.0),
    ] {
        let path = write(
            name,
            &format!("community_weight = {value}\n{}", valid()),
            0o600,
        );
        assert_eq!(
            config::load(&path).unwrap().community_weight,
            weight,
            "{name}"
        );
    }
}

#[test]
fn refuses_a_community_weight_out_of_range_or_not_a_number() {
    for (name, value) in [
        ("negative", "-0.5"),
        ("negative_whole", "-1"),
        ("nan", "nan"),
        ("infinite", "inf"),
        ("above_most", "10.5"),
        ("text", "\"1\""),
    ] {
        let path = write(
            &format!("weight_{name}"),
            &format!("community_weight = {value}\n{}", valid()),
            0o600,
        );
        let (error, message) = refusal(&path);
        assert!(
            matches!(error, ConfigError::NotAWeight { .. }),
            "{name}: {error:?}"
        );
        assert!(message.contains("`community_weight`"), "{message}");
    }
}

const BACKUP: &str = "[backup]\ndir = \"/Users/someone/mnt/backups\"\n";

#[test]
fn reads_the_backup_table_with_its_defaults() {
    let path = write("backup", &format!("{}{BACKUP}", valid()), 0o600);
    let backup = config::load(&path).unwrap().backup.unwrap();
    assert_eq!(backup.dir, PathBuf::from("/Users/someone/mnt/backups"));
    // Off, and the newest two sets, when absent (ADR 0039).
    assert!(!backup.daily);
    assert_eq!(backup.keep, 2);
    let path = write(
        "backup_set",
        &format!("{}{BACKUP}daily = true\nkeep = 30\n", valid()),
        0o600,
    );
    let backup = config::load(&path).unwrap().backup.unwrap();
    assert!(backup.daily);
    assert_eq!(backup.keep, 30);
    // `backup` reads the table alone, from the file as it is now.
    assert_eq!(config::backup(&path).unwrap(), Some(backup));
    let path = write("no_backup", &valid(), 0o600);
    assert!(config::load(&path).unwrap().backup.is_none());
    assert_eq!(config::backup(&path).unwrap(), None);
}

#[test]
fn refuses_backup_values_of_the_wrong_shape() {
    let base = valid();
    let cases = [
        (
            "backup_not_a_table",
            format!("backup = 1\n{base}"),
            "backup",
        ),
        (
            "backup_no_dir",
            format!("{base}[backup]\ndaily = true\n"),
            "backup.dir",
        ),
        (
            "backup_relative",
            format!("{base}[backup]\ndir = \"backups\"\n"),
            "backup.dir",
        ),
        (
            "backup_daily_not_a_bool",
            format!("{base}{BACKUP}daily = \"yes\"\n"),
            "backup.daily",
        ),
        (
            "backup_keep_zero",
            format!("{base}{BACKUP}keep = 0\n"),
            "backup.keep",
        ),
        (
            "backup_keep_text",
            format!("{base}{BACKUP}keep = \"7\"\n"),
            "backup.keep",
        ),
        (
            "backup_unknown",
            format!("{base}{BACKUP}dayly = true\n"),
            "backup.dayly",
        ),
    ];
    for (name, text, key) in cases {
        let path = write(name, &text, 0o600);
        let (error, message) = refusal(&path);
        assert!(message.contains(&format!("`{key}`")), "{name}: {message}");
        assert!(
            matches!(
                (name, &error),
                ("backup_not_a_table", ConfigError::NotATable { .. })
                    | ("backup_no_dir", ConfigError::MissingKey { .. })
                    | ("backup_relative", ConfigError::NotAbsolute { .. })
                    | ("backup_daily_not_a_bool", ConfigError::NotABool { .. })
                    | (
                        "backup_keep_zero" | "backup_keep_text",
                        ConfigError::NotACount { .. }
                    )
                    | ("backup_unknown", ConfigError::UnknownKey { .. })
            ),
            "{name}: {error:?}"
        );
        assert!(config::backup(&path).is_err(), "{name}");
    }
}

/// A `Backup` to save.
fn backup_to(dir: &str, daily: bool, keep: u32) -> config::Backup {
    config::Backup {
        dir: PathBuf::from(dir),
        daily,
        keep,
    }
}

/// A file with comments, odd spacing and a table after where `[backup]` goes, which the
/// writer must keep byte for byte.
fn commented() -> String {
    format!(
        "# the owner's notes\ndiscogs_token = \"{TOKEN}\"   # keep secret\n\n\
         player_token = \"{PLAYER_TOKEN}\"\ndata_dir = \"/Users/someone/data\"\n\
         [dumps]   # the NAS\ndir = \"/Users/someone/mnt/music/discogs\"\n\nmonthly = true\n"
    )
}

#[test]
fn saving_the_backup_appends_the_table_and_keeps_every_other_byte() {
    let before = commented();
    let path = write("save_append", &before, 0o600);
    config::save_backup(&path, &backup_to("/Volumes/NAS/backups", true, 3)).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.starts_with(&before), "{after}");
    assert_eq!(
        &after[before.len()..],
        "\n[backup]\ndir = \"/Volumes/NAS/backups\"\ndaily = true\nkeep = 3\n"
    );
    let config = config::load(&path).unwrap();
    assert_eq!(
        config.backup,
        Some(backup_to("/Volumes/NAS/backups", true, 3))
    );
    assert!(config.dumps.unwrap().monthly);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(setup::files(path.parent().unwrap()), ["config.toml"]);
}

#[test]
fn saving_the_backup_replaces_the_table_where_it_was() {
    let head = commented();
    let before = format!(
        "{head}\n[backup]  # nightly\ndir = \"/old\"\nkeep = 9\n\n[slskd]\n\
         url = \"http://127.0.0.1:5030\"\napi_key = \"{SLSKD_KEY}\"\n\
         downloads_dir = \"/Users/someone/soulseek/downloads\"\n{STAGING}"
    );
    let path = write("save_replace", &before, 0o600);
    config::save_backup(&path, &backup_to("/new", false, 7)).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    // The old table's lines, from its header to its last key, are gone; every other line,
    // the blank one after it included, is as it was, and the new table is at the end.
    let kept = before.replace("[backup]  # nightly\ndir = \"/old\"\nkeep = 9\n", "");
    let expected = format!("{kept}\n[backup]\ndir = \"/new\"\ndaily = false\nkeep = 7\n");
    assert_eq!(after, expected);
    let config = config::load(&path).unwrap();
    assert_eq!(config.backup, Some(backup_to("/new", false, 7)));
    assert_eq!(config.downloads.unwrap().slskd_api_key.secret(), SLSKD_KEY);
    // Saved again, the file doesn't grow.
    config::save_backup(&path, &backup_to("/new", false, 7)).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn saving_the_backup_keeps_the_comments_around_the_table_and_drops_those_in_it() {
    let head = commented();
    let table = "[backup]\n# where the sets go\ndir = '''\n/old\n[not a header]\n# not a comment'''\n\
                 \n  # every night\ndaily = true\nkeep = 9 # nine\n";
    let after_table = "\n# The downloads.\n# Both tables are needed.\n\n[slskd]\n";
    let before = format!(
        "{head}\n# Backups: see the README.\n{table}{after_table}\
         url = \"http://127.0.0.1:5030\"\napi_key = \"{SLSKD_KEY}\"\n\
         downloads_dir = \"/Users/someone/soulseek/downloads\"\n{STAGING}"
    );
    let path = write("save_comments", &before, 0o600);
    assert_eq!(
        config::backup(&path).unwrap().unwrap().dir,
        PathBuf::from("/old\n[not a header]\n# not a comment")
    );
    config::save_backup(&path, &backup_to("/new", false, 7)).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    // The comment above the header and the lines between the last key and the next table
    // stay byte for byte; the comments inside the table go with it.
    let kept = before.replace(table, "");
    assert!(kept.contains("# Backups: see the README.\n\n# The downloads."));
    let expected = format!("{kept}\n[backup]\ndir = \"/new\"\ndaily = false\nkeep = 7\n");
    assert_eq!(after, expected);
    // As the last table, a comment after its last key stays too.
    let before = format!("{head}\n[backup]\ndir = \"/old\"\n# kept\n\n# also kept\n");
    let path = write("save_comments_last", &before, 0o600);
    config::save_backup(&path, &backup_to("/new", true, 2)).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!(
            "{head}\n# kept\n\n# also kept\n\n[backup]\ndir = \"/new\"\ndaily = true\nkeep = 2\n"
        )
    );
}

#[test]
fn saving_the_backup_through_a_symlink_writes_the_file_it_points_at() {
    let real = write("save_symlink", &valid(), 0o600);
    let dir = real.parent().unwrap();
    let linked = dir.join("linked");
    fs::create_dir(&linked).unwrap();
    let link = linked.join("config.toml");
    std::os::unix::fs::symlink("../config.toml", &link).unwrap();
    config::save_backup(&link, &backup_to("/Volumes/NAS/backups", true, 3)).unwrap();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&real).unwrap(),
        format!(
            "{}\n[backup]\ndir = \"/Volumes/NAS/backups\"\ndaily = true\nkeep = 3\n",
            valid()
        )
    );
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(setup::files(&linked), ["config.toml"]);
    assert_eq!(setup::files(dir), ["config.toml", "linked"]);
    // `load` checks the mode of the file the link points at.
    fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
    let error = config::load(&link).unwrap_err();
    assert!(
        matches!(error, ConfigError::Permissions { mode: 0o644, .. }),
        "{error:?}"
    );
}

#[test]
fn saving_the_backup_escapes_the_folder_as_a_toml_string() {
    let path = write("save_escaped", &valid(), 0o600);
    let dir = "/Volumes/NAS/a \"quoted\" \\ folder\u{e9}\ttab";
    config::save_backup(&path, &backup_to(dir, false, 1)).unwrap();
    assert_eq!(
        config::backup(&path).unwrap(),
        Some(backup_to(dir, false, 1))
    );
}

#[test]
fn saving_the_backup_refuses_a_table_it_cant_edit_and_leaves_the_file() {
    let base = valid();
    for (name, text, says) in [
        (
            "save_dotted",
            format!("backup.dir = \"/x\"\n{base}"),
            "[backup] table",
        ),
        (
            "save_inline",
            format!("backup = {{ dir = \"/x\" }}\n{base}"),
            "[backup] table",
        ),
        (
            "save_spaced",
            format!("{base}[ backup ]\ndir = \"/x\"\n"),
            "[backup] table",
        ),
        (
            "save_quoted",
            format!("{base}[\"backup\"]\ndir = \"/x\"\n"),
            "[backup] table",
        ),
        // A sub-table is a key `load` doesn't know, refused before any edit.
        (
            "save_sub_table",
            format!("{base}[backup]\ndir = \"/x\"\n[backup.more]\nkeep = 1\n"),
            "`backup.more`",
        ),
    ] {
        let path = write(name, &text, 0o600);
        let error = config::save_backup(&path, &backup_to("/y", true, 2)).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains(&path.display().to_string()),
            "{name}: {message}"
        );
        assert!(message.contains(says), "{name}: {message}");
        for secret in SECRETS {
            assert!(!message.contains(secret), "{name}: {message}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "{name}");
        assert_eq!(
            setup::files(path.parent().unwrap()),
            ["config.toml"],
            "{name}"
        );
    }
}

#[test]
fn saving_the_backup_refuses_what_load_would_and_leaves_the_file() {
    let path = write("save_relative", &valid(), 0o600);
    let error = config::save_backup(&path, &backup_to("backups", true, 2)).unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::NotAbsolute {
                key: "backup.dir",
                ..
            }
        ),
        "{error:?}"
    );
    let error = config::save_backup(&path, &backup_to("/x", true, 0)).unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::NotACount {
                key: "backup.keep",
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), valid());
    // A file load refuses for another reason is refused, not rewritten, and so is one others
    // can read.
    let broken = format!("{}unknown_key = 1\n", valid());
    let path = write("save_broken", &broken, 0o600);
    let message = config::save_backup(&path, &backup_to("/x", true, 2))
        .unwrap_err()
        .to_string();
    assert!(message.contains("`unknown_key`"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    let path = write("save_readable", &valid(), 0o644);
    let error = config::save_backup(&path, &backup_to("/x", true, 2)).unwrap_err();
    assert!(
        matches!(error, ConfigError::Permissions { .. }),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), valid());
    assert_eq!(setup::files(path.parent().unwrap()), ["config.toml"]);
}
