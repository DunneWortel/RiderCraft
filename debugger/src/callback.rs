//! The object the .NET runtime tells about everything that happens. The
//! program stands still after each call until the engine lets it go on.

use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::Sender,
    },
};

use crate::{Message, com::*};

pub enum Callback {
    Breakpoint {
        thread: Thread,
        breakpoint: Breakpoint,
    },
    Step {
        thread: Thread,
        stepper: Stepper,
        /// It came to where an exception is handled.
        caught: bool,
    },
    /// `Debugger.Break()`
    Break {
        thread: Thread,
    },
    Exception {
        thread: Thread,
        kind: u32,
        frame: Option<Frame>,
    },
    Evaluated {
        failed: bool,
        eval: Eval,
    },
    ModuleLoaded(Module),
    ModuleUnloaded(Module),
    ThreadStarted(Thread),
    ThreadEnded(Thread),
    /// `Debug.WriteLine()`, `Trace.WriteLine()` or `Debugger.Log()`
    Logged {
        category: String,
        text: String,
    },
    /// Old code is about to run a line that has new code.
    Remap {
        thread: Thread,
        offset: u32,
    },
    /// A method has gone over to its new code.
    Remapped(Thread),
    Exited,
    Failed(i32),
    /// Nothing the engine cares about, but the program waits all the same.
    Other,
}

const MANAGED: Guid = Guid(0x3d6f5f60, 0x7538, 0x11d3, [0x8d, 0x5b, 0x00, 0x10, 0x4b, 0x35, 0xe7, 0xef]);
const MANAGED_2: Guid = Guid(0x250e5eea, 0xdb5c, 0x4c76, [0xb6, 0xf3, 0x8c, 0x46, 0xf1, 0x2e, 0x32, 0x03]);
const MANAGED_3: Guid = Guid(0x264ea0fc, 0x2591, 0x49aa, [0x86, 0x8e, 0x83, 0x5e, 0x65, 0x15, 0x32, 0x3f]);
const MANAGED_4: Guid = Guid(0x322911ae, 0x16a5, 0x49ba, [0x84, 0xa3, 0xed, 0x69, 0x67, 0x81, 0x38, 0xa3]);
const UNKNOWN: Guid = <Unknown as Interface>::ID;

type Raw = *mut c_void;
type Method = *const c_void;

/// One object with four method tables: a pointer to each is what the runtime
/// holds as that interface.
#[repr(C)]
struct Handler {
    tables: [*const Method; 4],
    count: AtomicU32,
    out: Sender<Message>,
}

struct Tables([Vec<Method>; 4]);
unsafe impl Send for Tables {}
unsafe impl Sync for Tables {}

/// Makes the object, with one reference that the caller owns.
pub fn handler(out: Sender<Message>) -> Pointer {
    static TABLES: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();
    let tables = TABLES.get_or_init(tables);
    let handler = Handler { tables: [0, 1, 2, 3].map(|at| tables.0[at].as_ptr()), count: AtomicU32::new(1), out };
    unsafe { Pointer::owned(Box::into_raw(Box::new(handler)).cast()) }.expect("a new object")
}

unsafe fn whole<const AT: usize>(this: Raw) -> *mut Handler {
    unsafe { this.cast::<Raw>().sub(AT).cast() }
}

unsafe extern "system" fn query<const AT: usize>(this: Raw, id: *const Guid, out: *mut Raw) -> i32 {
    unsafe {
        let at = match *id {
            UNKNOWN | MANAGED => 0,
            MANAGED_2 => 1,
            MANAGED_3 => 2,
            MANAGED_4 => 3,
            _ => {
                *out = std::ptr::null_mut();
                return E_NOINTERFACE;
            }
        };
        let handler = whole::<AT>(this);
        (*handler).count.fetch_add(1, Ordering::Relaxed);
        *out = handler.cast::<Raw>().add(at).cast();
        0
    }
}

unsafe extern "system" fn add<const AT: usize>(this: Raw) -> u32 {
    unsafe { (*whole::<AT>(this)).count.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release<const AT: usize>(this: Raw) -> u32 {
    unsafe {
        let handler = whole::<AT>(this);
        let left = (*handler).count.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(handler));
        }
        left
    }
}

unsafe fn send<const AT: usize>(this: Raw, what: Result<Callback>) -> i32 {
    // An argument that is missing must not leave the program standing.
    let what = what.unwrap_or(Callback::Other);
    let _ = unsafe { &(*whole::<AT>(this)).out }.send(Message::Callback(what));
    0
}

unsafe fn lent<T: Interface>(raw: Raw) -> Result<T> {
    unsafe { Pointer::borrowed(raw) }.map(T::wrap)
}

/// Methods nobody needs to hear of, by how many pointers or numbers they take.
/// All of these are passed in registers or cleaned up by the caller.
unsafe extern "system" fn other<const AT: usize>(this: Raw) -> i32 {
    unsafe { send::<AT>(this, Ok(Callback::Other)) }
}

unsafe extern "system" fn breakpoint(this: Raw, _: Raw, thread: Raw, breakpoint: Raw) -> i32 {
    unsafe {
        let what = || Ok(Callback::Breakpoint { thread: lent(thread)?, breakpoint: lent(breakpoint)? });
        send::<0>(this, what())
    }
}

unsafe extern "system" fn step(this: Raw, _: Raw, thread: Raw, stepper: Raw, reason: i32) -> i32 {
    unsafe {
        let caught = matches!(reason, 3 | 4);
        let what = || Ok(Callback::Step { thread: lent(thread)?, stepper: lent(stepper)?, caught });
        send::<0>(this, what())
    }
}

unsafe extern "system" fn stop(this: Raw, _: Raw, thread: Raw) -> i32 {
    unsafe { send::<0>(this, lent(thread).map(|thread| Callback::Break { thread })) }
}

unsafe extern "system" fn evaluated(this: Raw, _: Raw, _: Raw, eval: Raw) -> i32 {
    unsafe { send::<0>(this, lent(eval).map(|eval| Callback::Evaluated { failed: false, eval })) }
}

unsafe extern "system" fn eval_failed(this: Raw, _: Raw, _: Raw, eval: Raw) -> i32 {
    unsafe { send::<0>(this, lent(eval).map(|eval| Callback::Evaluated { failed: true, eval })) }
}

unsafe extern "system" fn exited(this: Raw, _: Raw) -> i32 {
    unsafe { send::<0>(this, Ok(Callback::Exited)) }
}

unsafe extern "system" fn module_loaded(this: Raw, _: Raw, module: Raw) -> i32 {
    unsafe { send::<0>(this, lent(module).map(Callback::ModuleLoaded)) }
}

unsafe extern "system" fn module_unloaded(this: Raw, _: Raw, module: Raw) -> i32 {
    unsafe { send::<0>(this, lent(module).map(Callback::ModuleUnloaded)) }
}

unsafe extern "system" fn thread_started(this: Raw, _: Raw, thread: Raw) -> i32 {
    unsafe { send::<0>(this, lent(thread).map(Callback::ThreadStarted)) }
}

unsafe extern "system" fn thread_ended(this: Raw, _: Raw, thread: Raw) -> i32 {
    unsafe { send::<0>(this, lent(thread).map(Callback::ThreadEnded)) }
}

unsafe extern "system" fn logged(this: Raw, _: Raw, _: Raw, _: i32, category: *const u16, text: *const u16) -> i32 {
    unsafe { send::<0>(this, Ok(Callback::Logged { category: string(category), text: string(text) })) }
}

/// Copies a string that ends with a zero.
unsafe fn string(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let length = unsafe { (0..).take_while(|at| *text.add(*at) != 0).count() };
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

unsafe extern "system" fn failed(this: Raw, _: Raw, code: i32, _: u32) -> i32 {
    unsafe { send::<0>(this, Ok(Callback::Failed(code))) }
}

unsafe extern "system" fn remap(this: Raw, _: Raw, thread: Raw, _: Raw, _: Raw, offset: u32) -> i32 {
    unsafe { send::<1>(this, lent(thread).map(|thread| Callback::Remap { thread, offset })) }
}

unsafe extern "system" fn remapped(this: Raw, _: Raw, thread: Raw, _: Raw) -> i32 {
    unsafe { send::<1>(this, lent(thread).map(Callback::Remapped)) }
}

unsafe extern "system" fn exception(this: Raw, _: Raw, thread: Raw, frame: Raw, _: u32, kind: i32, _: u32) -> i32 {
    unsafe {
        let what = || Ok(Callback::Exception { thread: lent(thread)?, kind: kind as u32, frame: lent(frame).ok() });
        send::<1>(this, what())
    }
}

fn tables() -> Tables {
    let mut managed = vec![query::<0> as Method, add::<0> as Method, release::<0> as Method];
    managed.resize(29, other::<0> as Method);
    managed[3] = breakpoint as Method;
    managed[4] = step as Method;
    managed[5] = stop as Method;
    managed[7] = evaluated as Method;
    managed[8] = eval_failed as Method;
    managed[10] = exited as Method;
    managed[11] = thread_started as Method;
    managed[12] = thread_ended as Method;
    managed[13] = module_loaded as Method;
    managed[14] = module_unloaded as Method;
    managed[17] = failed as Method;
    managed[18] = logged as Method;
    let mut second = vec![query::<1> as Method, add::<1> as Method, release::<1> as Method];
    second.resize(11, other::<1> as Method);
    second[3] = remap as Method;
    second[7] = exception as Method;
    second[9] = remapped as Method;
    let mut third = vec![query::<2> as Method, add::<2> as Method, release::<2> as Method];
    third.resize(4, other::<2> as Method);
    let mut fourth = vec![query::<3> as Method, add::<3> as Method, release::<3> as Method];
    fourth.resize(6, other::<3> as Method);
    Tables([managed, second, third, fourth])
}
