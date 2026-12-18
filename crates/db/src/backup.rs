//! Backups of what Zed keeps for you: its databases (spaces, labels, agent
//! sessions, open tabs, terminal layouts, the agent threads of Zed Agent),
//! `settings.json` and `keymap.json`.
//!
//! One is made at each start, before Zed opens its database (and so before a
//! new version changes it), and one a day while Zed runs. They go to
//! `<data dir>/backups/<date>_<time>/`, each with a `RESTORE.txt`. The last 10
//! are kept, plus the newest of each of the last 7 days.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use chrono::{Local, NaiveDateTime};
use sqlez::connection::Connection;

const NAME_FORMAT: &str = "%Y-%m-%d_%H-%M-%S";

/// Backs up the user's data now.
pub fn back_up() -> Result<PathBuf> {
    let backups = backups_dir();
    let now = Local::now();
    let destination = backups.join(now.format(NAME_FORMAT).to_string());
    if destination.exists() {
        return Ok(destination);
    }
    fs::create_dir_all(&destination)
        .with_context(|| format!("creating {}", destination.display()))?;

    let mut restore = Vec::new();
    for scope in database_scopes()? {
        let source = paths::database_dir().join(&scope).join("db.sqlite");
        let target = destination.join("db").join(&scope).join("db.sqlite");
        copy_database(&source, &target)?;
        restore.push((target, source));
    }
    let threads = paths::data_dir().join("threads").join("threads.db");
    if threads.exists() {
        let target = destination.join("threads").join("threads.db");
        copy_database(&threads, &target)?;
        restore.push((target, threads));
    }
    for file in [paths::settings_file(), paths::keymap_file()] {
        if let Some(name) = file.file_name()
            && file.exists()
        {
            let target = destination.join(name);
            fs::copy(file, &target).with_context(|| format!("copying {}", file.display()))?;
            restore.push((target, file.clone()));
        }
    }
    fs::write(
        destination.join("RESTORE.txt"),
        restore_instructions(
            &now.format("%Y-%m-%d %H:%M:%S").to_string(),
            &destination,
            &restore,
        ),
    )?;

    prune(&backups)?;
    Ok(destination)
}

/// Backs up the user's data when the newest backup is older than `age`.
pub fn back_up_if_older_than(age: Duration) -> Result<Option<PathBuf>> {
    let newest = backups(&backups_dir())?
        .into_iter()
        .map(|(time, _)| time)
        .max();
    let due = newest.is_none_or(|newest| {
        (Local::now().naive_local() - newest)
            .to_std()
            .is_ok_and(|elapsed| elapsed >= age)
    });
    if due { back_up().map(Some) } else { Ok(None) }
}

fn backups_dir() -> PathBuf {
    paths::data_dir().join("backups")
}

/// The database folders, such as `0-stable` and `0-global`, that hold a database.
fn database_scopes() -> Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(paths::database_dir()) else {
        return Ok(Vec::new());
    };
    let mut scopes = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.path().join("db.sqlite").exists() {
            scopes.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(scopes)
}

/// A consistent copy, even while another Zed writes to the database.
fn copy_database(source: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let connection = Connection::open_read_only(&source.to_string_lossy())
        .with_context(|| format!("opening {}", source.display()))?;
    let target_sql = target.to_string_lossy().replace('\'', "''");
    connection.exec(&format!("VACUUM INTO '{target_sql}'"))?()
        .with_context(|| format!("backing up {}", source.display()))
}

fn restore_instructions(time: &str, destination: &Path, restore: &[(PathBuf, PathBuf)]) -> String {
    let mut text = format!(
        "Zed backup made {time}.\n\n\
         To restore it:\n\
         1. Quit Zed.\n\
         2. Copy each file below over the one it came from. For a database, \
         also delete the `-wal` and `-shm` files next to it, or Zed replays \
         newer changes over the restored copy.\n\
         3. Start Zed.\n\n"
    );
    for (backup, original) in restore {
        let name = backup.strip_prefix(destination).unwrap_or(backup);
        text.push_str(&format!(
            "{}\n  -> {}\n",
            name.display(),
            original.display()
        ));
    }
    text
}

/// The backups by time, newest first.
fn backups(dir: &Path) -> Result<Vec<(NaiveDateTime, PathBuf)>> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(time) = NaiveDateTime::parse_from_str(&name, NAME_FORMAT)
            && entry.file_type()?.is_dir()
        {
            backups.push((time, entry.path()));
        }
    }
    backups.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(backups)
}

/// Keeps the last 10 backups and the newest of each of the last 7 days.
fn prune(dir: &Path) -> Result<()> {
    let today = Local::now().date_naive();
    let mut days_kept = Vec::new();
    for (index, (time, path)) in backups(dir)?.into_iter().enumerate() {
        let day = time.date();
        let recent_day = (today - day).num_days() < 7;
        let first_of_day = recent_day && !days_kept.contains(&day);
        if first_of_day {
            days_kept.push(day);
        }
        if index < 10 || first_of_day {
            continue;
        }
        fs::remove_dir_all(&path).with_context(|| format!("removing {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Timelike as _};

    fn make_backup(dir: &Path, time: NaiveDateTime) -> PathBuf {
        let path = dir.join(time.format(NAME_FORMAT).to_string());
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn prune_keeps_the_last_ten_and_one_a_day_for_a_week() {
        let dir = tempfile::tempdir().unwrap();
        // Noon, so the backups of "today" never cross midnight.
        let now = Local::now().date_naive().and_hms_opt(12, 0, 0).unwrap();
        // 20 backups a minute apart today, and 3 a day for the 10 days before.
        let today = (0..20)
            .map(|minutes| make_backup(dir.path(), now - ChronoDuration::minutes(minutes)))
            .collect::<Vec<_>>();
        let mut older = Vec::new();
        for days in 1..=10 {
            let day = (now - ChronoDuration::days(days))
                .date()
                .and_hms_opt(12, 0, 0)
                .unwrap();
            older.push(
                (0..3)
                    .map(|hours| make_backup(dir.path(), day - ChronoDuration::hours(hours)))
                    .collect::<Vec<_>>(),
            );
        }
        // Something else in the folder is left alone.
        let unrelated = dir.path().join("my-notes");
        fs::create_dir_all(&unrelated).unwrap();

        prune(dir.path()).unwrap();

        assert!(
            today[..10].iter().all(|path| path.exists()),
            "the last 10 stay"
        );
        assert!(
            today[10..].iter().all(|path| !path.exists()),
            "older ones of today go"
        );
        for (days_ago, day) in (1..).zip(&older) {
            assert_eq!(
                day[0].exists(),
                days_ago < 7,
                "the newest of {days_ago} days ago is kept only within a week"
            );
            assert!(day[1..].iter().all(|path| !path.exists()));
        }
        assert!(unrelated.exists());
    }

    #[test]
    fn copy_database_makes_a_readable_copy_while_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("db.sqlite");
        let writer = Connection::open_file(&source.to_string_lossy());
        for statement in [
            "CREATE TABLE spaces (name TEXT)",
            "INSERT INTO spaces VALUES ('one'), ('two')",
        ] {
            writer.exec(statement).unwrap()().unwrap();
        }

        let target = dir.path().join("backup/db/0-stable/db.sqlite");
        copy_database(&source, &target).unwrap();

        let copy = Connection::open_read_only(&target.to_string_lossy()).unwrap();
        let names = copy
            .select::<String>("SELECT name FROM spaces ORDER BY name")
            .unwrap()()
        .unwrap();
        assert_eq!(names, vec!["one".to_string(), "two".to_string()]);
    }

    #[test]
    fn restore_instructions_list_where_each_file_goes() {
        let destination = Path::new("/backups/2026-12-18_10-00-00");
        let text = restore_instructions(
            "2026-12-18 10:00",
            destination,
            &[(
                destination.join("db/0-stable/db.sqlite"),
                PathBuf::from("/data/db/0-stable/db.sqlite"),
            )],
        );
        assert!(text.contains("Quit Zed"));
        assert!(text.contains("db/0-stable/db.sqlite\n  -> /data/db/0-stable/db.sqlite"));
        assert!(text.contains("-wal"));
    }

    #[test]
    fn backups_are_listed_newest_first_and_other_folders_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now().naive_local().with_nanosecond(0).unwrap();
        let older = make_backup(dir.path(), now - ChronoDuration::hours(1));
        let newer = make_backup(dir.path(), now);
        fs::create_dir_all(dir.path().join("not-a-backup")).unwrap();
        fs::write(
            dir.path().join("2026-01-01_00-00-00"),
            "a file, not a folder",
        )
        .unwrap();

        let listed = backups(dir.path())
            .unwrap()
            .into_iter()
            .map(|(_, path)| path)
            .collect::<Vec<_>>();
        assert_eq!(listed, vec![newer, older]);
    }
}
