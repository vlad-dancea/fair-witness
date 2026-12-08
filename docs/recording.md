# Recording file activity

`fair-witness record` writes down every file event in a folder, one line of JSON per event, for later study. It is for studies of what researchers do in their folders, such as which files a DMP is about and which are noise. It needs no setup, no DAMAP login, no model and no network. It never reads a file's contents and never sends anything anywhere. You hand the recording over yourself.

`record` is separate from `run`. `run` leaves out [what is ignored](configuration.md#what-is-ignored), waits for the folder to be quiet and merges the events into change sets. `record` keeps every event as the system reported it, with the time it arrived and the file's size when `record` recorded it. A file created and deleted within a second shows up too, if `record` already watched its folder. [What each system records](#what-each-system-records) lists the exceptions on each system.

## Record a folder

1. Open a terminal in the folder you want to record.
2. Run `fair-witness record`.

   ```
   Recording every file event in /home/ada/phd to /home/ada/phd/.fair-witness/recording/events.jsonl. Stop with Ctrl+C or `fair-witness record stop`.
   ```

   `record` prints this line once it watches and has listed every folder, which can take a few seconds in a folder with many subfolders.

3. Leave it running while you work.

`record` records the project folder: the nearest folder at or above the current one that holds `.fair-witness/`, or the current folder if none does. `--project <dir>` starts from another folder, as it does for `run`. In a folder that was never set up, `record` creates `.fair-witness/` with the recording in it. `run` still asks you to run `setup` there first.

That `.fair-witness/` makes the recorded folder a project folder of its own. If you later set up a project in a folder above it, `setup`, `run` and `record` started inside the recorded folder still find the recorded folder first. After you hand over the recording, remove the recorded folder's `.fair-witness/`, and they find the project above.

To keep recording across restarts, start `record` when you log in, as [Start recording at login](#start-recording-at-login) shows. Each start adds to the same file.

### Check that it runs

Run `fair-witness record status` in the folder or any subfolder:

```
A recording of /home/ada/phd is running.
/home/ada/phd/.fair-witness/recording/events.jsonl holds 193147392 bytes, 184.2 MB.
The last line was written at 2026-12-03T14:02:11.204Z with the record `alive`.
```

While `record` runs, the last line is at most a minute old, since `record` writes an `alive` line every minute.

### Stop recording

Press `Ctrl+C` in the terminal that runs `record`. From any other terminal, run `fair-witness record stop` in the folder. `record stop` waits until the recorder has written its last line and exited, and then prints `Stopped the recording of <folder>.` A stop during a large burst first records the events that came before it. When that takes more than 30 seconds, `record stop` says that the recording still runs, and the recorder exits once it has caught up.

If you started `record` at login, first turn off the entry that starts it, as [Start recording at login](#start-recording-at-login) shows for each system. Otherwise it starts again at the next login, and on Windows within a minute.

### Hand over the recording

The recording is `.fair-witness/recording/events.jsonl` in the project folder. `record status` prints its full path. Stop the recorder, then copy the file. The file is plain text, so you can read it before you hand it over. Compress it first, since JSON lines compress well.

A `.gitignore` inside `.fair-witness/` keeps `recording/` out of git. A sync client such as Nextcloud or Dropbox uploads it with the rest of the folder, like every other file in it.

## Disk use

An `npm install` or a new Python environment can create hundreds of thousands of files, and each file brings a few lines of about 200 bytes. To keep the recording from filling the disk, `record` stops when the file reaches 2048 MB, where a MB is 1024 × 1024 bytes. It writes a last `stop` line with the reason `size_limit`, prints that the file has reached its limit and exits with code 1. `record` refuses to start while the file is at or over the limit, with the same message.

To change the limit, pass `--max-size <MB>`. The limit counts the whole file, across every start. The file can pass the limit by the line that reached it and the `stop` line.

## Start recording at login

`record` runs in the foreground until it is stopped. Your system's service manager can start it at login and start it again if it fails. The examples use the folder `phd` in your home folder and the path where the installer puts `fair-witness`. Replace them with yours. `command -v fair-witness` on macOS and Linux, or `Get-Command fair-witness` in PowerShell, prints the path.

On Linux with systemd, save this as `~/.config/systemd/user/fair-witness-record.service`:

```ini
[Unit]
Description=Record file events for a study

[Service]
ExecStart=%h/.local/bin/fair-witness record --project %h/phd
Restart=on-failure
RestartSec=60

[Install]
WantedBy=default.target
```

Then run `systemctl --user enable --now fair-witness-record`. `journalctl --user -u fair-witness-record` shows what `record` printed. `systemctl --user disable --now fair-witness-record` stops it for good.

On macOS, save this as `~/Library/LaunchAgents/org.fair-witness.record.plist`, with your user name in the paths:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>org.fair-witness.record</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/ada/.local/bin/fair-witness</string>
    <string>record</string>
    <string>--project</string>
    <string>/Users/ada/phd</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
</plist>
```

Then run `launchctl load ~/Library/LaunchAgents/org.fair-witness.record.plist`. To stop it for good, run `launchctl unload` with the same path and delete the file.

On Windows, create a task in PowerShell that starts `record` at logon without a window:

```powershell
$action = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument "--headless `"$env:USERPROFILE\.local\bin\fair-witness.exe`" record --project `"C:\Users\ada\phd`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$trigger.Repetition = (New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)).Repetition
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0 -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName 'fair-witness record' -Action $action -Trigger $trigger -Settings $settings
```

The task starts `record` at your next logon. From then on, Windows starts the task every minute, and `-MultipleInstances IgnoreNew` skips the start while `record` still runs. So when `record` ends for any reason, it starts again within a minute. `Start-ScheduledTask -TaskName 'fair-witness record'` starts `record` now, but the starts every minute begin only at the next logon.

`conhost.exe --headless` runs `record` without a console window, so no window can be closed by mistake. Microsoft does not document `--headless`. It was tested on Windows 11 25H2. Without a window, `record` shows no messages, so check it with `fair-witness record status` in the folder. The quotes around the two paths keep a path with spaces, such as `OneDrive - TU Wien`, in one piece.

By default, Windows does not start a task on battery power, stops it when the computer switches to battery and stops it after 72 hours. The settings turn these limits off.

To pause recording, disable the task first, or it starts `record` again within a minute. Then stop `record`:

```powershell
Disable-ScheduledTask -TaskName 'fair-witness record'
fair-witness record stop --project "C:\Users\ada\phd"
```

To go on recording, turn the task back on and start it:

```powershell
Enable-ScheduledTask -TaskName 'fair-witness record'
Start-ScheduledTask -TaskName 'fair-witness record'
```

As after the first `Start-ScheduledTask`, the starts every minute begin again only at the next logon.

To stop recording for good, remove the task and then stop `record`, since removing the task does not stop a `record` that runs:

```powershell
Unregister-ScheduledTask -TaskName 'fair-witness record' -Confirm:$false
fair-witness record stop --project "C:\Users\ada\phd"
```

## Paths and privacy

`record` writes each path as it is, relative to the project folder. The absolute path of the folder, which often holds your user name, appears nowhere in the file. File and folder names can still hold people's names or other personal data. `record` has no mode that hides names, because the analysis groups events by their names and extensions. The researcher who receives the recording removes or replaces names when exporting the data, before anything is published.

`record` leaves out only its own files: every path inside a `.fair-witness/` folder, at any depth. It records `.git/`, `node_modules/` and every other path that `run` ignores.

## The record format

The file holds one JSON object per line, in the order `record` wrote them. Each start of `record` is a session, and every line names its session. A line that is not valid JSON is the end of a line that a crash or a power cut cut off. Skip it.

Every line has these fields:

| Field | Value |
|---|---|
| `record` | What the line is: `start`, `marker`, `event`, `gap`, `alive` or `stop` |
| `time` | When it happened, in UTC, as RFC 3339 with up to nine digits after the second, such as `2026-12-03T14:02:11.204518391Z`. Trailing zeros are left out |
| `session` | The `time` of the session's `start` line, to the millisecond |

The other fields depend on `record`. Fields without a value are left out.

| `record` | Fields | When it comes |
|---|---|---|
| `start` | `format`, `version`, `os`, `backend`, `storage` | `record` started. `format` is the version of this format, now `2`. `version` is the version of fair-witness. `os` is `linux`, `macos` or `windows`. `backend` is the system's file event interface: `inotify` on Linux, `fsevents` on macOS and `read_directory_changes` on Windows. `storage` describes the project folder's storage, as [Storage](#storage) lists |
| `marker` | `path` | The file in `path` makes `run` skip its folder, and it was there when the session started. [Markers](#markers) explains |
| `event` | `event`, `path`, `entry`, `size`, `storage`, `tracker` | The system reported a file event, or `record` found a file in a new folder. [Events](#events) lists the fields |
| `gap` | `reason`, `path`, `message` | Events may be missing. [Gaps](#gaps) lists the reasons |
| `alive` | | `record` was running. It comes every minute |
| `stop` | `reason` | `record` stopped: `stopped` after `Ctrl+C`, a termination signal or `record stop`, and on Windows also when its console window closes, the user signs out or Windows shuts down or restarts, `size_limit` at the [size limit](#disk-use), `folder_gone` when the project folder was moved or deleted, or `failed` when the system stopped reporting events or `record` failed with an error, such as a full disk. After an error, `record` tries to write the `stop` line and then prints the error |

A session without a `stop` line ended without warning, such as in a crash or a power cut. The last line of the session says when the recorder was last alive. A gap of more than a minute between two lines of one session means the computer was asleep, or the recorder was stopped by the system.

```
{"time":"2026-12-03T09:00:00.120Z","session":"2026-12-03T09:00:00.120Z","record":"start","format":2,"version":"1.1.0","os":"linux","backend":"inotify","storage":{"kind":"local","filesystem":"ext4"}}
{"time":"2026-12-03T09:00:00.164Z","session":"2026-12-03T09:00:00.120Z","record":"marker","path":"env/pyvenv.cfg"}
{"time":"2026-12-03T09:00:04.318Z","session":"2026-12-03T09:00:00.120Z","record":"event","event":"create_file","path":"data/run-3.csv","entry":"file","size":0,"storage":"local"}
{"time":"2026-12-03T09:00:04.319Z","session":"2026-12-03T09:00:00.120Z","record":"event","event":"write","path":"data/run-3.csv","entry":"file","size":4096,"storage":"local"}
{"time":"2026-12-03T09:00:04.321Z","session":"2026-12-03T09:00:00.120Z","record":"event","event":"close_write","path":"data/run-3.csv","entry":"file","size":18211,"storage":"local"}
{"time":"2026-12-03T09:00:05.002Z","session":"2026-12-03T09:00:00.120Z","record":"event","event":"remove_file","path":"data/.~lock.run-3.csv#","entry":"gone","storage":"local"}
{"time":"2026-12-03T09:01:00.121Z","session":"2026-12-03T09:00:00.120Z","record":"alive"}
{"time":"2026-12-03T09:01:12.540Z","session":"2026-12-03T09:00:00.120Z","record":"stop","reason":"stopped"}
```

### Markers

`run` skips every folder that holds a cache tag or a Python virtual environment's `pyvenv.cfg`, as [What is ignored](configuration.md#what-is-ignored) lists. A `marker` line names such a file that was there when the session started, so that an analysis of the recording can skip the same folders as `run`.

- A file counts as it does for `run`. It is a regular file named `pyvenv.cfg`, or a regular file named `CACHEDIR.TAG` that starts with `Signature: 8a477f597d28d172789f06886806bc55`. A link or a folder with either name does not count.
- As each session starts, `record` lists every folder in the project folder, without following links and without the `.fair-witness/` folders. It writes a `marker` line for each file that counts. The lines come after the `start` line and before the first `event` line of the session, on every system.
- `path` is the file's path relative to the project folder, written as [Paths](scripting.md#paths) describes. The line names no other file in the folder.
- A marker made during the session comes as `event` lines, like any other file. A marker removed during the session gets its `event` lines and no `marker` line.
- `record` writes the lines whatever `.fair-witness/ignore` says. A `!` rule there can make `run` keep a folder with a marker, so judge the recording with the project's rules.
- A folder that `record` cannot list gets an `unwatched` gap on every system, as [Gaps](#gaps) describes. Its markers and its events may be missing.

### Events

| Field | Value |
|---|---|
| `event` | What happened, as the table below lists |
| `path` | The path relative to the project folder, written as [Paths](scripting.md#paths) describes, or `.` for the project folder itself |
| `entry` | What `record` found at the path when it recorded the event: `file`, `folder`, `link` for a symbolic link, `other`, `gone` when nothing was there any more, or `unreadable` when the system refused to say |
| `size` | The file's size in bytes when `record` recorded the event. Only a `file` has one |
| `storage` | The kind of storage that holds the path, as [Storage](#storage) lists |
| `tracker` | A number that the two sides of one rename share, on Linux only |

`record` reads `entry` and `size` when it records the event, which is at once while the folder is quiet. During a burst, such as a large install, events wait in memory for their turn, so `record` can read `entry` and `size` well after `time`. In a test on a GitHub Actions Windows runner, `record` caught up within a second after bursts of 20,000 events in 3.6 to 5.5 seconds. A short-lived file can be gone by then, so a `create_file` with `entry` `gone` is normal.

| `event` | Meaning |
|---|---|
| `create_file`, `create_folder`, `create` | A file or folder was created. `create` comes when the system does not say which |
| `remove_file`, `remove_folder`, `remove` | A file or folder was removed |
| `write` | The contents changed |
| `close_write` | A program that had written to the file closed it |
| `metadata` | Permissions, times, owner or extended attributes changed |
| `modify` | Something changed, and the system does not say what |
| `rename_from`, `rename_to` | The old and the new name of a rename. On Linux both carry the same `tracker` |
| `rename` | A rename, without the side. The path that is `gone` is the old name |
| `found` | Not a system event. `record` found the file in a folder that was just created, moved in or renamed, as [Linux](#linux) explains |
| `other` | An event that fits none of the above |

`record` leaves out reads. Only Linux reports that a file was opened or read, and a shell prompt that runs `git status` opens every folder of a repository. A `close_write` still tells when a program finished writing.

### Gaps

| `reason` | Meaning |
|---|---|
| `overflow` | The system dropped events because they came faster than `record` read them. Any change around `time` may be missing. On macOS, `path` names the folder whose events are missing |
| `unwatched` | `record` could not watch or list the folder in `path`, so its events may be missing from `time` on. `message` says why, such as the system's limit on watched folders. On Linux, `record` tries again for every folder created later. A folder that was removed before `record` could watch it gets no gap. Its `create_folder` and `remove_folder` lines show that it was there |
| `error` | The system reported an error that names no folder. `message` says what it was |

### Storage

The `storage` of a `start` line describes the project folder:

| Field | Value |
|---|---|
| `kind` | `local`, `network`, `removable`, `sync` or `unknown` |
| `filesystem` | The file system's name as the system gives it, such as `ext4`, `apfs`, `NTFS`, `nfs4` or `fuse.sshfs` |
| `sync` | The sync client that manages the folder, such as `dropbox` or `nextcloud`, for the kind `sync` |

The `storage` of an `event` line is the `kind` alone.

`record` decides the kind once for the project folder as it starts. It decides again for a path on another device, such as a share mounted inside the folder, the first time an event comes from there. A sync client comes first, so a Dropbox folder on a USB disk is `sync`. When the system answers none of the questions, the kind is `unknown`.

| Kind | Linux | macOS | Windows |
|---|---|---|---|
| `sync` | A folder at or above the project folder holds the marker of a sync client | The same markers, or the folder is in `~/Library/CloudStorage/`, where Dropbox, Google Drive and OneDrive keep their folders, or in iCloud Drive | The same markers, or the folder is in a sync root that the client registered with Windows, as OneDrive does. `sync` holds the name the client registered, in lowercase |
| `network` | The mount's file system is one systemd counts as network, such as `nfs4`, `cifs` or `smb3`, or a FUSE file system that reaches a server, such as `fuse.sshfs`, `fuse.rclone` or `fuse.gvfsd-fuse`, or a share from a virtual machine's host, `9p` or `virtiofs` | The volume is not local | The drive is remote, as with a mapped network drive or a UNC path |
| `removable` | The disk sits on USB, an SD card reader or FireWire, or says it is removable | The volume is removable, as an external disk or a disk image is | The drive is removable |
| `local` | Any other mount | Any other volume | Any other drive |

The markers are the ones the clients' documentation or source names:

| Marker | `sync` |
|---|---|
| `.dropbox.cache` | `dropbox` |
| `.sync_*.db` or `._sync_*.db` | `nextcloud`, also for the ownCloud client, which keeps the same journal |
| `.stfolder` | `syncthing` |
| `.megaignore` | `mega` |

`record` cannot tell:

- whether the sync client runs, or is paused
- folders synced by clients that leave no marker, such as Seafile, pCloud or the OneDrive client for Linux
- a USB hard disk on Windows, which Windows reports as a fixed drive
- a folder that was copied with a client's marker in it, which still counts as synced
- the device of a path inside the project folder on Windows. Every event there gets the project folder's kind

## What each system records

`record` uses the file event interface of the system through the [notify](https://github.com/notify-rs/notify) crate. The three systems report different details, so compare recordings across systems with care.

### Linux

Linux reports events through inotify, one watch per folder.

- Every event comes on its own, in order, with `create_file` or `create_folder`, `write`, `close_write`, `metadata`, `rename_from` and `rename_to` with a shared `tracker`, and `remove_file` or `remove_folder`.
- `record` watches each folder separately. A folder it cannot watch gets an `unwatched` gap, and the other folders go on. When a folder is created, `record` watches it and then lists what it holds. Each file and folder it finds there gets a `found` line, so files written before the watch was in place still show up. Such a file comes only as `found`, without its `create_file` and `write` lines, and a file created and removed again before the watch was in place leaves no line. A file written while `record` lists the folder can come both as `found` and as `create_file`. A folder moved into the project folder, or renamed inside it, gets its watches and its `found` lines the same way.
- A folder that is removed or renamed can come twice, once from its parent folder and once from itself.
- The system keeps at most `fs.inotify.max_queued_events` events, 16384 by default, for `record` to read. Past that it drops events, and `record` writes an `overflow` gap. It then watches the folders created meanwhile, without `found` lines.
- Each user may watch at most `fs.inotify.max_user_watches` folders. Past that, each folder gets an `unwatched` gap. Raise the limit with `sudo sysctl fs.inotify.max_user_watches=<number>`.
- On a network share, such as NFS, SMB or sshfs, inotify reports only the changes made on this computer.

### macOS

macOS reports events through FSEvents, one stream for the whole folder.

- An event can carry several flags at once, so one file can get `create_file`, `write` and `remove_file` lines with the same `time`. A flag can also repeat an earlier event on the same path.
- A rename comes as `rename` without a side and without a `tracker`. The path that is `gone` is the old name.
- There is no `close_write` and no `found`.
- When FSEvents drops events, `record` writes an `overflow` gap with the folder to look through, when FSEvents gives one.
- On a network share, FSEvents reports only the changes made on this computer.

### Windows

Windows reports events through `ReadDirectoryChangesW`, one watch for the whole folder.

- A created entry comes as `create_file` or `create_folder` when the path still exists as `record` receives the event, and as `create` when it is already gone. A removed entry comes as `remove`, without saying whether it was a file or a folder.
- A change to the contents, the size, the times or the attributes comes as `modify`.
- A create, a remove or a rename inside a folder nearly always brings a `modify` line for that folder too. In a test of `record` 1.0.31 on Windows 11, 159,832 of 272,348 `modify` lines named a folder. A change directly in the project folder brought no `modify` line for `.`.
- A rename comes as `rename_from` and then `rename_to`, without a `tracker`.
- A rename that changes only the case of a name, such as `renamed.csv` to `Renamed.CSV`, comes as a `remove` of the old name with `entry` `file`, and then `rename_from` and `rename_to`. The file was not removed. NTFS ignores case, so the old name still led to the file when `record` read `entry`. The test did not establish why Windows reports the `remove`. Two paths that differ only in case name the same file on Windows.
- There is no `close_write` and no `found`. A folder moved into the project folder comes as one `create_folder` line, and the files in it get no lines. In the test, a moved-in folder that held six files gave a `create_folder` line and a `modify` line for its subfolder, and no line for any of the files. On Linux, `record` lists such a folder and writes `found` lines, as [Linux](#linux) describes. A folder copied in is different, because each file is created inside the project folder. In the test, each file of a copied folder got a `create_file` line.
- `record` records no change behind a junction, the Windows link to a folder. It records neither changes in the folder that the junction leads to nor files written through the junction's path inside the project folder. In the test, writes of both kinds left no line. The [marker listing](#markers) does not follow a junction either, because it follows no link.
- Windows holds the events of the folder in a buffer of 64 KB until `record` takes them. `record` takes them on a thread that does nothing else. On a GitHub Actions Windows runner, it recorded every one of 5000 files that eight threads wrote and renamed in about 5 seconds, some 20,000 events. A faster burst can still fill the buffer. Windows then drops every event in it, and `record` writes an `overflow` gap without a `path`.
- When the console window of `record` closes, the user signs out or Windows shuts down or restarts, `record` writes a `stop` line with the reason `stopped`, as Linux and macOS do on the termination signal they send. Windows waits only a few seconds for it.
- When Windows reports an error for the folder, it stops watching it. `record` then writes a `stop` line with the reason `failed`, prints the error and exits with code 1.
- While `record` runs, Windows refuses to rename the project folder with "Access is denied". `record` keeps its recording open inside the folder, and Windows renames no folder that holds an open file. A rename of the project folder therefore never gives `folder_gone` on Windows. `Remove-Item -Recurse` reported that it deleted the project folder, but `record` was still running 20 seconds later. Once `record` ended, the folder and the recording in it were gone. `record` looks for the project folder once a minute, so the test did not show whether `record` stops with `folder_gone` after a delete.
- On an SMB share, Windows reported the changes made on this computer and some of the changes made on the server. In the test, the share came from a Samba server. Windows reported a file and a folder that the server created at the top of the share. It missed a file that the server created inside that new folder. The test did not establish why, and it did not cover changes made by a third computer.
