//! The browser extension's entry points, over plain WebAssembly memory: the
//! extension asks for a buffer (`alloc`), writes UTF-8 JSON into it, and
//! calls `check`, which takes the buffer and answers with another one, its
//! address and length packed in a u64; the extension reads it and gives it
//! back (`dealloc`).

use serde::Deserialize;

use crate::{Filter, Found, List};

/// A buffer of `len` bytes for the extension to write into.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
}

/// Gives back a buffer from `alloc` or an answer.
///
/// # Safety
/// `ptr` and `len` are those of a buffer this module made, given back once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

/// Takes a buffer from `alloc` back, as text.
unsafe fn input(ptr: *mut u8, len: usize) -> String {
    let bytes = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn answer(text: String) -> u64 {
    let bytes = text.into_bytes().into_boxed_slice();
    let len = bytes.len() as u64;
    let ptr = Box::into_raw(bytes).cast::<u8>() as usize as u64;
    (ptr << 32) | len
}

#[derive(Deserialize)]
struct Rule {
    rule: String,
    list: List,
}

#[derive(Deserialize)]
struct Tab {
    url: String,
    /// The name of the tab's group; none if it's in none.
    #[serde(default)]
    group: Option<String>,
    /// In a group whose name couldn't be read (`Found::InUnknownGroup`).
    #[serde(default)]
    group_unknown: bool,
}

#[derive(Deserialize)]
struct Check {
    rules: Vec<Rule>,
    tabs: Vec<Tab>,
}

/// `{"rules": [{"rule": ..., "list": "allow" | "deny"}], "tabs": [{"url":
/// ..., "group": ...}]}`: whether the rules let each tab through, as `{"allowed": [...]}`,
/// decided as the server decides (`Filter::with_added`), and the rules it
/// couldn't read (`unread`). An address that isn't a web page is let through.
/// Bad input gets `{"error": ...}`.
///
/// # Safety
/// `ptr` and `len` are those of a buffer from `alloc`, which this takes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn check(ptr: *mut u8, len: usize) -> u64 {
    let text = unsafe { input(ptr, len) };
    let reply = match serde_json::from_str::<Check>(&text) {
        Ok(check) => {
            let rules: Vec<(String, List)> = check.rules.into_iter().map(|r| (r.rule, r.list)).collect();
            let filter = Filter::default().with_added(&rules);
            let allowed: Vec<bool> = check
                .tabs
                .iter()
                .map(|tab| {
                    let found = if tab.group_unknown {
                        Found::InUnknownGroup
                    } else {
                        Found::InTab(tab.group.as_deref())
                    };
                    crate::urls::normalize(&tab.url).map_or(true, |url| filter.allows_found(&url, found))
                })
                .collect();
            // A rule it can't read, from a newer or older tabkeeper: the
            // extension won't guess.
            serde_json::json!({ "allowed": allowed, "unread": filter.unread() })
        }
        Err(err) => serde_json::json!({ "error": err.to_string() }),
    };
    answer(reply.to_string())
}
