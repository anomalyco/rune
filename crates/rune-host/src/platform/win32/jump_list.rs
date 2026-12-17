//! The taskbar's jump list (`crate::jump_list`), through the shell's `ICustomDestinationList`, on
//! a thread of its own: made on the first list, asleep on its channel in between, its own COM
//! apartment. Each entry is a shell link to this executable with the entry's argument.

#![allow(unsafe_code)]

use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

use rune_core::com::{ComInterface, ComPtr, ComResult, Guid, PropVariant, co_create};
use rune_core::text::encode_wide_nul;
use rune_win32::Win32::Foundation::PROPERTYKEY;
use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;

use super::win_com::shell::{
    CLSID_DESTINATION_LIST, CLSID_ENUMERABLE_OBJECT_COLLECTION, CLSID_SHELL_LINK,
    ICustomDestinationList, IObjectArray, IObjectCollection, IPropertyStore, IShellLinkW,
};
use super::win_com::{ComGuard, take_out_ptr};
use crate::app::shell_hooks::{JumpItem, JumpList};

/// `PKEY_Title`: an entry's title (a shell link's own name is its target's).
const TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: Guid::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9).to_sys(),
    pid: 2,
};

struct Worker {
    to: Sender<JumpList>,
    last: Option<JumpList>,
}

static WORKER: OnceLock<Mutex<Worker>> = OnceLock::new();

#[doc(hidden)] pub fn set(list: JumpList) {
    let worker = WORKER.get_or_init(|| {
        let (to, from) = channel();
        let spawned = std::thread::Builder::new().name("rune-jump-list".into()).spawn(move || run(from));
        if let Err(e) = spawned { eprintln!("rune: jump list: {e}"); }
        Mutex::new(Worker { to, last: None })
    });
    let mut w = worker.lock().unwrap_or_else(|e| e.into_inner());
    if w.last.as_ref() == Some(&list) { return; }
    w.last = Some(list.clone());
    w.to.send(list).ok();
}

fn run(from: Receiver<JumpList>) {
    // Declare apartment guard first so `CoUninitialize` runs after every COM call finishes.
    let Ok(_com) = ComGuard::enter_sta() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    while let Ok(mut list) = from.recv() {
        // Only the newest of lists sent meanwhile.
        while let Ok(newer) = from.try_recv() { list = newer; }
        let started = crate::time::now();
        // SAFETY: shell COM calls in this thread's apartment.
        match unsafe { commit(&list, &exe) } {
            Ok(n) => eprintln!("rune: jump list: {n} entries committed in {} µs off the UI thread", started.elapsed().as_micros()),
            Err(e) => eprintln!("rune: jump list: {e}"),
        }
    }
}

unsafe fn commit(list: &JumpList, exe: &[u16]) -> ComResult<usize> {
    // SAFETY: shell COM calls in this thread's apartment, on objects made here.
    unsafe {
        let dest: ComPtr<ICustomDestinationList> =
            co_create(&CLSID_DESTINATION_LIST, CLSCTX_INPROC_SERVER)?;
        let mut slots = 0u32;
        let mut removed_raw = ptr::null_mut();
        let removed: ComPtr<IObjectArray> = take_out_ptr(
            (dest.vtbl().BeginList)(dest.as_raw(), &mut slots, &IObjectArray::IID, &mut removed_raw),
            removed_raw,
        )?;
        let removed = removed_arguments(&removed);
        let mut n = 0;
        if !list.tasks.is_empty() {
            let tasks = collection(&list.tasks, list.lead.as_deref(), exe, &HashSet::new())?;
            (dest.vtbl().AddUserTasks)(dest.as_raw(), tasks.as_raw()).ok()?;
            n += list.tasks.len();
        }
        for (name, items) in &list.categories {
            let kept_count = items.iter().filter(|i| !removed.contains(&i.argument)).count();
            if kept_count == 0 { continue; }
            let entries = collection(items, list.lead.as_deref(), exe, &removed)?;
            let name_w = encode_wide_nul(name);
            // A category the person removed entries from, or that policy hides, is skipped.
            if (dest.vtbl().AppendCategory)(dest.as_raw(), name_w.as_ptr(), entries.as_raw()).is_ok() {
                n += kept_count;
            }
        }
        (dest.vtbl().CommitList)(dest.as_raw()).ok()?;
        Ok(n)
    }
}

/// The arguments of the entries the person removed: Windows refuses a list that adds them back.
unsafe fn removed_arguments(removed: &ComPtr<IObjectArray>) -> HashSet<String> {
    // SAFETY: reads the shell's array of links.
    unsafe {
        let mut count = 0u32;
        if (removed.vtbl().GetCount)(removed.as_raw(), &mut count).is_err() {
            return HashSet::new();
        }
        (0..count)
            .filter_map(|i| {
                let mut raw = ptr::null_mut();
                let link: ComPtr<IShellLinkW> = take_out_ptr(
                    (removed.vtbl().GetAt)(removed.as_raw(), i, &IShellLinkW::IID, &mut raw),
                    raw,
                )
                .ok()?;
                let mut buf = [0u16; 2048];
                (link.vtbl().GetArguments)(link.as_raw(), buf.as_mut_ptr(), buf.len() as i32)
                    .ok()
                    .ok()?;
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                Some(last_argument(&String::from_utf16_lossy(&buf[..len])))
            })
            .collect()
    }
}

unsafe fn collection(
    items: &[JumpItem],
    lead: Option<&str>,
    exe: &[u16],
    removed: &HashSet<String>,
) -> ComResult<ComPtr<IObjectArray>> {
    use std::fmt::Write as _;
    // SAFETY: shell COM calls on objects made here.
    unsafe {
        let all: ComPtr<IObjectCollection> =
            co_create(&CLSID_ENUMERABLE_OBJECT_COLLECTION, CLSCTX_INPROC_SERVER)?;
        let mut arguments = String::new();
        for item in items.iter().filter(|i| !removed.contains(&i.argument)) {
            let link: ComPtr<IShellLinkW> = co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER)?;
            (link.vtbl().SetPath)(link.as_raw(), exe.as_ptr()).ok()?;
            arguments.clear();
            match lead {
                Some(lead) => { write!(arguments, "\"{lead}\" \"{}\"", item.argument).ok(); }
                None => { write!(arguments, "\"{}\"", item.argument).ok(); }
            }
            let args_w = encode_wide_nul(&arguments);
            (link.vtbl().SetArguments)(link.as_raw(), args_w.as_ptr()).ok()?;
            (link.vtbl().SetIconLocation)(link.as_raw(), exe.as_ptr(), 0).ok()?;
            if !item.description.is_empty() {
                let desc_w = encode_wide_nul(&item.description);
                (link.vtbl().SetDescription)(link.as_raw(), desc_w.as_ptr()).ok()?;
            }
            let props: ComPtr<IPropertyStore> = link.cast()?;
            let title = PropVariant::from_wide(&item.title)?;
            (props.vtbl().SetValue)(props.as_raw(), &TITLE, title.as_raw_ptr()).ok()?;
            (props.vtbl().Commit)(props.as_raw()).ok()?;
            (all.vtbl().AddObject)(all.as_raw(), link.as_raw()).ok()?;
        }
        all.cast()
    }
}

/// An entry's own argument: the last one on its link's command line, after any `lead`.
fn last_argument(s: &str) -> String {
    let s = s.trim();
    match s.strip_suffix('"').and_then(|rest| rest.rfind('"').map(|at| &rest[at + 1..])) {
        Some(quoted) => quoted.to_owned(),
        None => s.rsplit(' ').next().unwrap_or_default().to_owned(),
    }
}
