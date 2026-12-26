//! Several pictures opened at once in Explorer, which starts lightcheck for
//! each of them. The first one shows its own right away and listens for a
//! while, and the others hand it their file and end, before they have read or
//! drawn anything.
//!
//! They meet at a pipe that only the same person can open, in the same session
//! and with the same rights. Whatever goes wrong there, a picture gets a window
//! of its own.

use crate::folder;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, Owned, PWSTR};

/// Those that Explorer starts within this of the one before belong together, in
/// the 100 ns that Windows counts in.
const NEXT: u64 = 10_000_000;
/// The first one listens until none has come for so long. A busy computer may
/// take its time between starting them and their getting here.
const LATE: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 10 });
/// How long to wait for the other side, which answers at once unless the
/// computer is very busy.
const ANSWER: Duration = Duration::from_secs(5);
/// More than a path can have, in bytes.
const MOST: usize = 1 << 16;

/// Files that others brought, until the window takes them. `None` once it
/// takes no more.
pub struct Brought(Mutex<Option<Vec<PathBuf>>>);

impl Default for Brought {
    fn default() -> Brought {
        Brought(Mutex::new(Some(Vec::new())))
    }
}

impl Brought {
    fn lock(&self) -> MutexGuard<'_, Option<Vec<PathBuf>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Gives whether the window will see to it.
    pub fn add(&self, file: PathBuf) -> bool {
        self.lock().as_mut().map(|files| files.push(file)).is_some()
    }

    pub fn take(&self) -> Vec<PathBuf> {
        self.lock().as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// To add with from another thread. It takes no more once the window is
    /// gone, also where that was a crash.
    pub fn taker(self: &Arc<Brought>) -> impl Fn(PathBuf) -> bool + use<> {
        let brought = Arc::downgrade(self);
        move |file| brought.upgrade().is_some_and(|brought| brought.add(file))
    }

    /// Those that came too late for the window.
    pub fn close(&self) -> Vec<PathBuf> {
        self.lock().take().unwrap_or_default()
    }
}

/// What to do with the file lightcheck was started with.
pub enum Start {
    /// Show it, and those that others bring here.
    First(Pipe),
    /// Nothing, as another one shows it.
    Shown,
    /// Show it, and no other.
    Alone,
}

pub fn start(file: &Path) -> Start {
    Place::own("").map_or(Start::Alone, |place| place.start(file))
}

/// Where those that belong together meet.
struct Place {
    name: HSTRING,
    /// Who may use it.
    person: String,
    rights: String,
    /// When this process was started.
    started: u64,
}

/// How handing over a file went.
enum Handed {
    Over,
    /// The first one is gone, or leaves because this one was started too long
    /// after it, so there may be room for another.
    Nobody,
    /// It doesn't answer, or isn't one of us.
    Refused,
}

impl Place {
    fn own(more: &str) -> windows::core::Result<Place> {
        let mut token = HANDLE::default();
        let (mut session, mut size) = (0u32, 0);
        // SAFETY: the token is closed once it goes, and there is as much room
        // for the session as is said.
        let token = unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token)?;
            let token = Owned::new(token);
            let to = Some((&raw mut session).cast());
            GetTokenInformation(*token, TokenSessionId, to, 4, &raw mut size)?;
            token
        };
        let person = of_token(&token, TokenUser)?;
        let rights = of_token(&token, TokenIntegrityLevel)?;
        let app = env!("CARGO_PKG_NAME");
        Ok(Place {
            name: format!(r"\\.\pipe\{app}{more}-{session}-{rights}-{person}").into(),
            person,
            rights,
            started: started()?,
        })
    }

    fn start(&self, file: &Path) -> Start {
        let mut whole = None;
        // The first one may end at any moment, and then another is it. Where
        // there is none again and again, Windows won't have the pipe.
        for _ in 0..20 {
            if let Ok(pipe) = self.listen() {
                return Start::First(pipe);
            }
            // A slow disk has nobody else wait, as the pipe isn't open yet.
            let file = whole.get_or_insert_with(|| folder::as_stored(file));
            match self.hand_over(file) {
                Ok(Handed::Over) => return Start::Shown,
                Ok(Handed::Nobody) => std::thread::sleep(Duration::from_millis(5)),
                Ok(Handed::Refused) | Err(_) => break,
            }
        }
        Start::Alone
    }

    /// Makes the pipe, which only one can at a time.
    fn listen(&self) -> windows::core::Result<Pipe> {
        // Owned by the person rather than, as an administrator's things are,
        // by all administrators, and open to nobody else, nor to a program of
        // theirs with fewer rights.
        let Place { person, rights, .. } = self;
        let who = format!("O:{person}D:P(A;;GA;;;{person})S:(ML;;NW;;;{rights})");
        let mut may = PSECURITY_DESCRIPTOR::default();
        // SAFETY: what Windows makes of the text is given back once the pipe is
        // made, and the handle is a new one.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(who),
                SDDL_REVISION_1,
                &raw mut may,
                None,
            )?;
            let _may = Owned::new(HLOCAL(may.0));
            let may = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: may.0,
                bInheritHandle: false.into(),
            };
            let pipe = CreateNamedPipeW(
                &self.name,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                MOST as u32,
                0,
                Some(&raw const may),
            );
            if pipe.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            Pipe::new(OwnedHandle::from_raw_handle(pipe.0), self.started)
        }
    }

    /// `file` is its whole path.
    fn hand_over(&self, file: &Path) -> io::Result<Handed> {
        let since = Instant::now();
        let pipe = loop {
            let open = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAG_OVERLAPPED.0)
                // Whoever made it learns who this is and can't act as them.
                .security_qos_flags(SECURITY_IDENTIFICATION.0)
                .open(self.name.to_os_string());
            match open {
                Ok(file) => break Pipe::new(file.into(), self.started)?,
                // It hears one at a time.
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                    if since.elapsed() > ANSWER * 2 {
                        return Ok(Handed::Refused);
                    }
                    // SAFETY: a name that ends in a zero, and a number.
                    let _ = unsafe { WaitNamedPipeW(&self.name, 100) };
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Handed::Nobody),
                Err(e) => return Err(e),
            }
        };
        if pipe.owner()? != self.person {
            return Ok(Handed::Refused);
        }
        let path: Vec<u8> = file
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect();
        let size = path.len() as u32;
        let whole = [&self.started.to_le_bytes()[..], &size.to_le_bytes(), &path].concat();
        let answer = pipe.write(&whole).and_then(|()| pipe.read(&mut [0]));
        Ok(match answer {
            Ok(()) => Handed::Over,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Handed::Refused,
            Err(_) => Handed::Nobody,
        })
    }
}

pub fn started() -> windows::core::Result<u64> {
    let (mut start, mut rest) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [end, kernel, user] = &mut rest;
    // SAFETY: each of the four has room for one time.
    unsafe { GetProcessTimes(GetCurrentProcess(), &raw mut start, end, kernel, user) }?;
    Ok(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
}

/// Who a token is for, or what rights it has, as Windows writes that.
fn of_token(token: &Owned<HANDLE>, kind: TOKEN_INFORMATION_CLASS) -> windows::core::Result<String> {
    // In eights, so that what has pointers in it lies as it should.
    let mut room = [0u64; 32];
    let mut size = 0;
    // SAFETY: there is as much room as is said, and what comes for both kinds
    // starts with a pointer to a SID, further on in it.
    unsafe {
        let to = Some(room.as_mut_ptr().cast());
        GetTokenInformation(**token, kind, to, size_of_val(&room) as u32, &raw mut size)?;
        text(room.as_ptr().cast::<SID_AND_ATTRIBUTES>().read().Sid)
    }
}

/// # Safety
/// It has to be a SID.
unsafe fn text(sid: PSID) -> windows::core::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: Windows makes a text that ends in a zero, given back here.
    unsafe {
        ConvertSidToStringSidW(sid, &raw mut text)?;
        let _text = Owned::new(HLOCAL(text.0.cast()));
        Ok(text.to_string()?)
    }
}

/// One end of the pipe.
pub struct Pipe {
    pipe: OwnedHandle,
    /// Set when what was asked of the pipe is done.
    done: Owned<HANDLE>,
    started: u64,
}

// SAFETY: a handle is good in every thread.
unsafe impl Send for Pipe {}

impl Pipe {
    fn new(pipe: OwnedHandle, started: u64) -> windows::core::Result<Pipe> {
        // SAFETY: a new event, without a name.
        let done = unsafe { Owned::new(CreateEventW(None, true, false, None)?) };
        Ok(Pipe {
            pipe,
            done,
            started,
        })
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.pipe.as_raw_handle())
    }

    /// Gives `add` the files others bring, until none has come for a while, one
    /// comes that was started later than those, or it takes no more.
    pub fn listen(self, mut add: impl FnMut(PathBuf) -> bool) {
        let mut last = self.started;
        while self.wait().is_ok() {
            // One that gave up waiting shows its file itself.
            if let Ok((started, file)) = self.receive()
                && self.has_other_end()
            {
                if started.saturating_sub(last) > NEXT || !add(file) {
                    return;
                }
                last = last.max(started);
                // Once it has read that, it goes, and so may the answer.
                let _ = self.write(&[1]).and_then(|()| self.read(&mut [0]));
            }
            // SAFETY: this end is the one that may.
            let _ = unsafe { DisconnectNamedPipe(self.handle()) };
        }
    }

    /// Until another one comes.
    fn wait(&self) -> io::Result<()> {
        // SAFETY: `within` keeps what it is given for as long as it takes.
        let connect = |done| unsafe { ConnectNamedPipe(self.handle(), Some(done)) };
        match self.within(LATE, connect) {
            // It came and went before this end was ready.
            Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA.to_hresult().0) => Ok(()),
            done => done.map(|_| ()),
        }
    }

    fn has_other_end(&self) -> bool {
        // SAFETY: a look that takes nothing out.
        unsafe { PeekNamedPipe(self.handle(), None, 0, None, None, None) }.is_ok()
    }

    /// When the other one was started, and its file.
    fn receive(&self) -> io::Result<(u64, PathBuf)> {
        let (mut started, mut size) = ([0; 8], [0; 4]);
        self.read(&mut started)?;
        self.read(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MOST {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut path = vec![0; size];
        self.read(&mut path)?;
        let (path, _) = path.as_chunks();
        let path: Vec<u16> = path.iter().map(|&two| u16::from_le_bytes(two)).collect();
        let path = OsString::from_wide(&path).into();
        Ok((u64::from_le_bytes(started), path))
    }

    fn read(&self, mut to: &mut [u8]) -> io::Result<()> {
        while !to.is_empty() {
            let count = self.within(ANSWER, |done| {
                // SAFETY: `within` keeps both for as long as it takes.
                unsafe { ReadFile(self.handle(), Some(to), None, Some(done)) }
            })?;
            to = &mut to[count..];
        }
        Ok(())
    }

    fn write(&self, mut from: &[u8]) -> io::Result<()> {
        while !from.is_empty() {
            let count = self.within(ANSWER, |done| {
                // SAFETY: `within` keeps both for as long as it takes.
                unsafe { WriteFile(self.handle(), Some(from), None, Some(done)) }
            })?;
            from = &from[count..];
        }
        Ok(())
    }

    /// Asks something of the pipe and waits until it is done, but no longer
    /// than this. Gives how many bytes went through it.
    fn within(
        &self,
        most: Duration,
        ask: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<usize> {
        let mut state = OVERLAPPED {
            hEvent: *self.done,
            ..Default::default()
        };
        let mut count = 0;
        match ask(&raw mut state) {
            // The other end was there before this one asked for it.
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(0),
            Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(e.into()),
            _ => {}
        }
        // SAFETY: neither `state` nor what `ask` had read or written goes before
        // Windows is through with it, which it is after the second call.
        unsafe {
            let late = WaitForSingleObject(*self.done, most.as_millis() as u32) != WAIT_OBJECT_0;
            if late {
                let _ = CancelIoEx(self.handle(), Some(&raw const state));
            }
            match GetOverlappedResult(self.handle(), &raw const state, &raw mut count, true) {
                Ok(()) => Ok(count as usize),
                Err(_) if late => Err(io::ErrorKind::TimedOut.into()),
                Err(e) => Err(e.into()),
            }
        }
    }

    /// Who it belongs to.
    fn owner(&self) -> windows::core::Result<String> {
        let (mut owner, mut about) = (PSID::default(), PSECURITY_DESCRIPTOR::default());
        // SAFETY: the owner lies in what Windows gives, which is given back
        // here.
        unsafe {
            GetSecurityInfo(
                self.handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&raw mut owner),
                None,
                None,
                None,
                Some(&raw mut about),
            )
            .ok()?;
            let _about = Owned::new(HLOCAL(about.0));
            text(owner)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// A meeting place that no other test has.
    fn place(name: &str) -> Place {
        Place::own(&format!("-{name}-{}", std::process::id())).unwrap()
    }

    /// Listens until no more come, and gives what did.
    fn all(pipe: Pipe) -> Vec<PathBuf> {
        let mut files = Vec::new();
        pipe.listen(|file| {
            files.push(file);
            true
        });
        files
    }

    #[test]
    fn a_hundred_at_once_find_one_that_takes_them_all() {
        let place = &place("many");
        let mut files: Vec<PathBuf> = (0..100).map(|i| format!(r"C:\{i}.jpg").into()).collect();
        files.sort();
        let whole = |file: &PathBuf| match place.start(file) {
            Start::First(pipe) => [vec![file.clone()], all(pipe)].concat(),
            Start::Shown => Vec::new(),
            Start::Alone => panic!("{} is left alone", file.display()),
        };
        let mut lists: Vec<_> = thread::scope(|scope| {
            let started: Vec<_> = files
                .iter()
                .map(|file| scope.spawn(|| whole(file)))
                .collect();
            let lists = started.into_iter().map(|one| one.join().unwrap());
            lists.filter(|list| !list.is_empty()).collect()
        });
        assert_eq!(lists.len(), 1, "one takes them all");
        lists[0].sort();
        assert_eq!(lists[0], files);
        // Later, there is room for another first one.
        let later = place.start(Path::new("later.jpg"));
        assert!(matches!(later, Start::First(_)));
    }

    #[test]
    fn whatever_a_file_is_called_it_arrives_as_it_is() {
        let place = &place("names");
        let long = format!(r"\\?\C:\{}.tif", "long ".repeat(6000));
        // The last has half of a pair in it, which is no text.
        let half: Vec<u16> = r"C:\half ".encode_utf16().chain([0xd83d, 0x5f]).collect();
        let names = [
            r"\\server\share\õ ü\日本 🦆%1.jpg".into(),
            long.into(),
            OsString::from_wide(&half),
        ];
        let names = names.map(PathBuf::from);
        let Start::First(pipe) = place.start(Path::new("first.jpg")) else {
            panic!("there is none before it");
        };
        let taken = thread::scope(|scope| {
            let taken = scope.spawn(|| all(pipe));
            for name in &names {
                assert!(matches!(place.start(name), Start::Shown));
            }
            taken.join().unwrap()
        });
        assert_eq!(taken, names);
    }

    #[test]
    fn one_started_later_has_a_window_of_its_own_and_so_do_those_after_it() {
        let mut place = place("later");
        let mut start = |after: u64, name: &str| {
            place.started += after;
            place.start(Path::new(name))
        };
        let Start::First(pipe) = start(0, r"C:\1.jpg") else {
            panic!("there is none before it");
        };
        thread::scope(|scope| {
            let taken = scope.spawn(|| all(pipe));
            // Each of them follows the one before.
            assert!(matches!(start(NEXT, r"C:\2.jpg"), Start::Shown));
            assert!(matches!(start(NEXT, r"C:\3.jpg"), Start::Shown));
            let Start::First(pipe) = start(NEXT + 1, r"C:\4.jpg") else {
                panic!("it was started too long after them");
            };
            let more = scope.spawn(|| all(pipe));
            assert!(matches!(start(0, r"C:\5.jpg"), Start::Shown));
            let two = [r"C:\2.jpg", r"C:\3.jpg"].map(PathBuf::from);
            assert_eq!(taken.join().unwrap(), two);
            assert_eq!(more.join().unwrap(), [PathBuf::from(r"C:\5.jpg")]);
        });
    }

    #[test]
    fn where_the_first_one_dies_or_leaves_another_takes_over() {
        let place = &place("dies");
        let file = Path::new(r"C:\one.jpg");
        let Start::First(pipe) = place.start(file) else {
            panic!("there is none before it");
        };
        thread::scope(|scope| {
            // It ends in the middle of being told, without an answer.
            let next = scope.spawn(|| place.start(file));
            pipe.wait().unwrap();
            assert_eq!(pipe.receive().unwrap().1, file);
            drop(pipe);
            let Start::First(pipe) = next.join().unwrap() else {
                panic!("nobody shows it");
            };
            // It is about to close its window, and takes nothing more.
            let next = scope.spawn(|| place.start(file));
            pipe.listen(|_| false);
            assert!(matches!(next.join().unwrap(), Start::First(_)));
        });
    }

    #[test]
    fn one_that_never_answers_or_never_speaks_holds_nobody_up_for_long() {
        let place = &place("silent");
        let since = Instant::now();
        let Start::First(pipe) = place.start(Path::new("first.jpg")) else {
            panic!("there is none before it");
        };
        assert!(matches!(place.start(Path::new("second.jpg")), Start::Alone));
        thread::scope(|scope| {
            let taken = scope.spawn(|| all(pipe));
            let open = || {
                let mut open = std::fs::OpenOptions::new();
                open.read(true).write(true).open(place.name.to_os_string())
            };
            // The one before has just gone.
            let silent = std::iter::repeat_with(open).find_map(Result::ok);
            assert!(matches!(
                place.start(Path::new(r"C:\third.jpg")),
                Start::Shown
            ));
            drop(silent);
            assert_eq!(taken.join().unwrap(), [PathBuf::from(r"C:\third.jpg")]);
        });
        assert!(since.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn where_there_can_be_no_pipe_a_picture_does_not_wait_for_one() {
        let mut place = place("none");
        place.rights = "nothing that Windows knows".into();
        let since = Instant::now();
        assert!(matches!(place.start(Path::new("one.jpg")), Start::Alone));
        assert!(since.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn only_the_same_person_may_come_near_the_pipe() {
        let place = place("rights");
        let pipe = place.listen().unwrap();
        assert_eq!(pipe.owner().unwrap(), place.person);
        let mut about = PSECURITY_DESCRIPTOR::default();
        let mut said = PWSTR::null();
        let what =
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        // SAFETY: what Windows gives is given back.
        let said = unsafe {
            GetSecurityInfo(
                pipe.handle(),
                SE_KERNEL_OBJECT,
                what,
                None,
                None,
                None,
                None,
                Some(&raw mut about),
            )
            .ok()
            .unwrap();
            let _about = Owned::new(HLOCAL(about.0));
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                about,
                SDDL_REVISION_1,
                what,
                &raw mut said,
                None,
            )
            .unwrap();
            let _said = Owned::new(HLOCAL(said.0.cast()));
            said.to_string().unwrap()
        };
        // One entry, for whom Windows may have a short word.
        let (_, may) = said.split_once("D:P(A;;").expect(&said);
        let (may, rest) = may.split_once(')').unwrap();
        let mut who = PSID::default();
        let name = HSTRING::from(may.rsplit(';').next().unwrap());
        // SAFETY: a text that ends in a zero, and what comes of it is given back.
        let who = unsafe {
            ConvertStringSidToSidW(&name, &raw mut who).unwrap();
            let _who = Owned::new(HLOCAL(who.0));
            text(who).unwrap()
        };
        assert_eq!(who, place.person, "{said}");
        // Wine leaves out the one that keeps programs with fewer rights away, and
        // for an administrator Windows says first that such are handed down.
        let away = rest.strip_prefix("S:").map(|s| s.trim_start_matches("AI"));
        assert!(
            rest.is_empty() || away.is_some_and(|s| s.starts_with("(ML;;NW;;;")),
            "{said}"
        );
        assert!(place.listen().is_err(), "there is room for one");
    }

    #[test]
    fn what_comes_as_the_window_closes_is_told_apart_from_what_came_before() {
        let brought = Brought::default();
        assert!(brought.add("a".into()) && brought.add("b".into()));
        assert_eq!(brought.take(), ["a", "b"].map(PathBuf::from));
        assert!(brought.add("c".into()));
        assert_eq!(brought.close(), [PathBuf::from("c")]);
        assert!(!brought.add("d".into()));
        assert!(brought.take().is_empty() && brought.close().is_empty());
        // A crash closes nothing.
        let brought = Arc::<Brought>::default();
        let take = brought.taker();
        assert!(take("e".into()) && brought.take() == [PathBuf::from("e")]);
        drop(brought);
        assert!(!take("f".into()));
    }
}
