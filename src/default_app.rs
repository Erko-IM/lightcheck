//! Making lightcheck the app that pictures open with, and undoing that.
//!
//! On Windows an app can do so for the formats nobody has picked an app for.
//! Where somebody has, Windows lets only them change it, in its settings.

/// What programs for editing keep their own work in, or what isn't only a
/// picture. These stay with the app they have.
const OTHERS: &[&str] = &[
    "cbz", "kra", "ora", "pdd", "psb", "psd", "svg", "svgz", "xcf",
];

/// Which formats open with lightcheck.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    pub all: usize,
    /// Those that open with another app, or with none.
    pub left: Vec<String>,
    /// lightcheck was made their app, and that can be undone.
    pub taken: bool,
}

/// How it stands, once lightcheck was made the app for all of them, or for
/// none but those it was for before. `None` is to only look. Gives nothing
/// where lightcheck isn't installed, as the system then couldn't start it.
pub fn stand(take: Option<bool>) -> Option<Standing> {
    system::stand(take)
}

/// Takes them once more where they were taken and an update, which first
/// removes the old version, has given them back.
pub fn stay() {
    // Asked at every start, when finding out how each format stands would keep
    // Windows busy with a hundred questions.
    if !system::taken() {
        system::stand(Some(true));
    }
}

#[cfg(windows)]
mod system {
    use super::{OTHERS, Standing};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Registry::*;
    use windows::Win32::UI::Shell::*;
    use windows::core::{HSTRING, PCWSTR};

    /// What the installer calls a picture of lightcheck's, and where what was
    /// there before is written down. Its uninstaller goes by both, too
    /// (packaging/associations.nsh).
    const PICTURE: &str = "lightcheck.picture";
    const BEFORE: &str = r"Software\lightcheck\Before";

    pub fn stand(take: Option<bool>) -> Option<Standing> {
        stand_for(&ends(), PICTURE, BEFORE, take)
    }

    fn ends() -> Vec<String> {
        let ends = crate::read::ends().filter(|end| !OTHERS.contains(end));
        ends.map(|end| format!(".{end}")).collect()
    }

    fn stand_for(
        ends: &[String],
        picture: &str,
        before: &str,
        take: Option<bool>,
    ) -> Option<Standing> {
        text(
            HKEY_CLASSES_ROOT,
            &format!(r"{picture}\shell\open\command"),
            "",
        )?;
        match take {
            Some(true) => ends.iter().for_each(|end| take_one(end, picture, before)),
            Some(false) => give_back(ends, picture, before),
            None => {}
        }
        if take.is_some() {
            // SAFETY: tells Explorer to look again, and needs nothing for it.
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        }
        // SAFETY: what is made is gone before the second call.
        let left = unsafe {
            let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let left = left(ends, picture);
            if ready.is_ok() {
                CoUninitialize();
            }
            left
        };
        Some(Standing {
            all: ends.len(),
            left: left?,
            taken: taken_from(ends, before),
        })
    }

    pub fn taken() -> bool {
        taken_from(&ends(), BEFORE)
    }

    fn taken_from(ends: &[String], before: &str) -> bool {
        let known = |end: &String| text(HKEY_CURRENT_USER, before, end).is_some();
        ends.iter().any(known)
    }

    /// The endings whose files open with something else.
    ///
    /// # Safety
    ///
    /// COM must be ready on this thread.
    unsafe fn left(ends: &[String], picture: &str) -> Option<Vec<String>> {
        // SAFETY: as the caller says, and what Windows gives is given back.
        unsafe {
            let kind = &ApplicationAssociationRegistration;
            let asked: IApplicationAssociationRegistration =
                CoCreateInstance(kind, None, CLSCTX_INPROC_SERVER).ok()?;
            let ours = |end: &String| {
                let name = HSTRING::from(end);
                let Ok(now) = asked.QueryCurrentDefault(&name, AT_FILEEXTENSION, AL_EFFECTIVE)
                else {
                    return false;
                };
                let same = now.to_string().is_ok_and(|now| now == picture);
                CoTaskMemFree(Some(now.0.cast()));
                same
            };
            Some(ends.iter().filter(|end| !ours(end)).cloned().collect())
        }
    }

    fn class(end: &str) -> String {
        format!(r"Software\Classes\{end}")
    }

    fn take_one(end: &str, picture: &str, before: &str) {
        let now = text(HKEY_CURRENT_USER, &class(end), "").unwrap_or_default();
        // Written down first, or it could be lost in between.
        if now != picture && write(before, end, &now) {
            write(&class(end), "", picture);
        }
    }

    fn give_back(ends: &[String], picture: &str, before: &str) {
        for end in ends {
            let Some(was) = text(HKEY_CURRENT_USER, before, end) else {
                continue;
            };
            let class = class(end);
            // Another app may have been made the one for it since.
            if text(HKEY_CURRENT_USER, &class, "").is_some_and(|now| now == picture) {
                if was.is_empty() {
                    delete(&class, "");
                } else {
                    write(&class, "", &was);
                }
            }
            delete(before, end);
        }
    }

    /// A text in the registry, the one a key has without a name for "".
    fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let mut room = [0u16; 1024];
        let mut size = size_of_val(&room) as u32;
        // SAFETY: `size` is the room there is, in bytes.
        let found = unsafe {
            let to = Some(room.as_mut_ptr().cast());
            RegGetValueW(
                root,
                &key,
                &name,
                RRF_RT_REG_SZ,
                None,
                to,
                Some(&raw mut size),
            )
        };
        let text = String::from_utf16_lossy(&room[..(size as usize / 2).saturating_sub(1)]);
        (found == ERROR_SUCCESS).then_some(text)
    }

    fn write(key: &str, name: &str, text: &str) -> bool {
        let [key, name, text] = [key, name, text].map(HSTRING::from);
        // With the zero it ends in.
        let size = (text.len() as u32 + 1) * 2;
        // SAFETY: the text is that long, and ends in a zero.
        let done = unsafe {
            let text = Some(PCWSTR(text.as_ptr()).0.cast());
            RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, REG_SZ.0, text, size)
        };
        done == ERROR_SUCCESS
    }

    fn delete(key: &str, name: &str) {
        let [key, name] = [key, name].map(HSTRING::from);
        // SAFETY: two texts that end in a zero.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) };
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn formats_open_with_the_app_that_takes_them_and_as_before_once_it_gives_them_back() {
            let own = format!("lightcheck-test-{}", std::process::id());
            let (picture, before) = (format!("{own}.picture"), format!(r"Software\{own}"));
            // One without an app, and one that has another.
            let ends = ["one", "two"].map(|end| format!(".{own}-{end}"));
            let other = format!("{own}.other");
            assert_eq!(stand_for(&ends, &picture, &before, Some(true)), None);
            for app in [&picture, &other] {
                let command = format!(r"Software\Classes\{app}\shell\open\command");
                assert!(write(&command, "", r#""C:\Windows\notepad.exe" "%1""#));
            }
            assert!(write(&class(&ends[1]), "", &other));

            let stand = |take| stand_for(&ends, &picture, &before, take).unwrap();
            let first = Standing {
                all: 2,
                left: ends.to_vec(),
                taken: false,
            };
            assert_eq!(stand(None), first);
            let all = Standing {
                left: Vec::new(),
                taken: true,
                ..first.clone()
            };
            // Taken twice, what was there before is still known.
            assert_eq!(
                [Some(true), Some(true), None].map(stand),
                [&all; 3].map(Clone::clone)
            );
            assert_eq!(stand(Some(false)), first);
            assert_eq!(text(HKEY_CURRENT_USER, &class(&ends[0]), ""), None);
            assert_eq!(
                text(HKEY_CURRENT_USER, &class(&ends[1]), ""),
                Some(other.clone())
            );

            // Someone has picked another app in between, and keeps it.
            stand(Some(true));
            write(&class(&ends[0]), "", &other);
            stand(Some(false));
            assert_eq!(
                text(HKEY_CURRENT_USER, &class(&ends[0]), ""),
                Some(other.clone())
            );

            let keys = ends.iter().map(|end| class(end));
            let apps = [&picture, &other].map(|app| class(app));
            for key in keys.chain(apps).chain([before]) {
                let key = HSTRING::from(key);
                // SAFETY: a text that ends in a zero.
                let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &key) };
            }
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::{OTHERS, Standing};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::{env, fs, io};

    const APP: &str = "lightcheck.desktop";
    const GROUP: &str = "[Default Applications]";
    /// The kinds of OTHERS, by the names desktops have for them.
    const THEIRS: &[&str] = &[
        "application/vnd.comicbook+zip",
        "application/x-krita",
        "image/openraster",
        "image/svg+xml",
        "image/svg+xml-compressed",
        "image/vnd.adobe.photoshop",
        "image/x-psd",
        "image/x-xcf",
    ];

    /// The app of each kind, "" for one that has none.
    type Apps = BTreeMap<String, String>;

    pub fn stand(take: Option<bool>) -> Option<Standing> {
        let _ = OTHERS;
        let folder = |name: &str, or: &str| {
            let set = env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            set.or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(or)))
        };
        let shared = env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty());
        let shared = shared.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let mut installed =
            env::split_paths(&shared).chain(folder("XDG_DATA_HOME", ".local/share"));
        if !installed.any(|folder| folder.join("applications").join(APP).exists()) {
            return None;
        }
        let list = folder("XDG_CONFIG_HOME", ".config")?.join("mimeapps.list");
        stand_in(&list, &before()?, take).ok()
    }

    pub fn taken() -> bool {
        before().is_some_and(|before| before.exists())
    }

    /// Where what was there before is written down.
    fn before() -> Option<PathBuf> {
        Some(crate::settings::folder()?.join("default-apps-before"))
    }

    fn kinds() -> impl Iterator<Item = &'static str> {
        let entry = include_str!("../packaging/lightcheck.desktop");
        let kinds = entry
            .lines()
            .find_map(|line| line.strip_prefix("MimeType="));
        let kinds = kinds.unwrap_or_default().split(';');
        kinds.filter(|kind| !kind.is_empty() && !THEIRS.contains(kind))
    }

    fn stand_in(list: &Path, before: &Path, take: Option<bool>) -> io::Result<Standing> {
        let read = |path: &Path| match fs::read_to_string(path) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            text => text,
        };
        let mut text = read(list)?;
        let was = apps(&read(before)?);
        let now = apps(&text);
        let of = |kind: &str| now.get(kind).cloned().unwrap_or_default();
        match take {
            Some(true) => {
                let mut was = was;
                for kind in kinds().filter(|kind| of(kind) != APP) {
                    was.insert(kind.into(), of(kind));
                }
                // Written down first, or it could be lost in between.
                write(before, &with(GROUP, &was, true))?;
                let ours = kinds().map(|kind| (kind.into(), APP.into())).collect();
                text = with(&text, &ours, false);
                write(list, &text)?;
            }
            Some(false) => {
                // Another app may have been made the one for some since.
                let back = was.into_iter().filter(|(kind, _)| of(kind) == APP);
                text = with(&text, &back.collect(), false);
                write(list, &text)?;
                let _ = fs::remove_file(before);
            }
            None => {}
        }
        let now = apps(&text);
        let ours = |kind: &&str| now.get(*kind).is_some_and(|app| app == APP);
        Ok(Standing {
            all: kinds().count(),
            left: kinds().filter(|kind| !ours(kind)).map(Into::into).collect(),
            taken: before.exists(),
        })
    }

    /// Whole or not at all, as every app of the desktop goes by it.
    fn write(path: &Path, text: &str) -> io::Result<()> {
        // What it leads to stays a link's own.
        let path = path.canonicalize().unwrap_or_else(|_| path.into());
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = path.with_extension(format!("{}.new", std::process::id()));
        fs::write(&new, text)?;
        fs::rename(&new, path)
    }

    /// Each line, and whether it is one in the group of default apps.
    fn lines(list: &str) -> impl Iterator<Item = (&str, bool)> {
        let mut within = false;
        list.lines().map(move |line| {
            let heads = line.trim_start().starts_with('[');
            if heads {
                within = line.trim() == GROUP;
            }
            (line, within && !heads)
        })
    }

    /// Its apps for each kind, the one to open it with first.
    fn apps(list: &str) -> Apps {
        let ours = lines(list).filter(|(_, within)| *within);
        let pairs = ours.filter_map(|(line, _)| line.split_once('='));
        pairs
            .map(|(kind, apps)| {
                let apps = apps.trim().trim_end_matches(';');
                (kind.trim().into(), apps.into())
            })
            .collect()
    }

    /// The list with these apps in it. A kind whose app is "" is left out, but
    /// where `empty` ones are to be known too.
    fn with(list: &str, apps: &Apps, empty: bool) -> String {
        let told = |line: &str| {
            let kind = line.split_once('=').map(|(kind, _)| kind.trim());
            kind.is_some_and(|kind| apps.contains_key(kind))
        };
        let mut out: Vec<String> = Vec::new();
        let mut end = None;
        for (line, within) in lines(list) {
            if !(within && told(line)) {
                out.push(line.into());
            }
            if line.trim() == GROUP || within && !line.trim().is_empty() {
                end = Some(out.len());
            }
        }
        let end = end.unwrap_or_else(|| {
            if out.last().is_some_and(|line| !line.trim().is_empty()) {
                out.push(String::new());
            }
            out.push(GROUP.into());
            out.len()
        });
        let new = apps.iter().filter(|(_, app)| empty || !app.is_empty());
        out.splice(end..end, new.map(|(kind, app)| format!("{kind}={app}")));
        out.join("\n") + "\n"
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_desktop_opens_pictures_with_lightcheck_until_it_gives_them_back() {
            let folder = env::temp_dir().join(format!("lightcheck-apps-{}", std::process::id()));
            let (list, before) = (folder.join("mimeapps.list"), folder.join("own/before"));
            let first = "[Added Associations]\nimage/png=gimp.desktop;\n\n[Default Applications]\nimage/png=eog.desktop;shotwell.desktop\ntext/html=firefox.desktop\nimage/svg+xml=inkscape.desktop\n\n[Removed Associations]\nimage/gif=eog.desktop\n";
            fs::create_dir_all(&folder).unwrap();
            fs::write(&list, first).unwrap();
            let stand = |take| stand_in(&list, &before, take).unwrap();
            let read = || fs::read_to_string(&list).unwrap();

            let all = kinds().count();
            assert_eq!((stand(None).left.len(), stand(None).taken), (all, false));
            for take in [Some(true), Some(true), None] {
                let standing = stand(take);
                assert_eq!((standing.left.len(), standing.taken), (0, true));
            }
            let taken = read();
            assert!(taken.starts_with("[Added Associations]\nimage/png=gimp.desktop;\n\n[Default"));
            assert!(taken.ends_with("\n\n[Removed Associations]\nimage/gif=eog.desktop\n"));
            for line in [
                "text/html=firefox.desktop",
                "image/svg+xml=inkscape.desktop",
                "image/png=lightcheck.desktop",
                "image/jpeg=lightcheck.desktop",
            ] {
                assert!(taken.lines().any(|l| l == line), "{line}");
            }

            // One has got another app since.
            fs::write(
                &list,
                taken.replace("image/gif=lightcheck", "image/gif=gifs"),
            )
            .unwrap();
            stand(Some(false));
            let back = apps(&read());
            assert_eq!(back["image/png"], "eog.desktop;shotwell.desktop");
            assert_eq!(back["image/gif"], "gifs.desktop");
            assert_eq!(back.len(), 4, "{back:?}");
            assert!(!before.exists());

            // There is no list at first.
            fs::remove_file(&list).unwrap();
            assert_eq!(stand(Some(true)).left.len(), 0);
            assert_eq!(read().lines().next(), Some(GROUP));
            stand(Some(false));
            assert!(apps(&read()).is_empty());
            fs::remove_dir_all(&folder).unwrap();
        }
    }
}
