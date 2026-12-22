//! The parts of Microsoft's ICorDebug interfaces that are used, called through
//! their method tables.

use std::{ffi::c_void, fmt, mem::MaybeUninit, ptr::NonNull};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

/// A failed call's HRESULT.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failed(pub i32);

pub const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
pub const E_POINTER: i32 = 0x8000_4003_u32 as i32;
/// A change added the field, and the program has not used it in this object.
pub const NEW_FIELD: i32 = 0x8013_1342_u32 as i32;

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let what = match self.0 as u32 {
            0x8013_1301 => "the program has ended",
            0x8013_1302 => "the program is running",
            0x8013_1303 => "the class is not loaded yet",
            0x8013_1304 => "the value is not available here",
            0x8013_1309 | 0x8013_130A => "there is no code for this method",
            0x8013_1313 | 0x8013_1C23 => "the thread is not at a place where code can be run",
            0x8013_131A => "the static member is not available yet",
            0x8013_1342 => "the program has not used the new field yet",
            0x8013_134F => "the value is no longer valid",
            0x8013_1C26 => "code cannot be run from optimized code",
            code => return write!(f, "the .NET runtime refused (0x{code:08x})"),
        };
        f.write_str(what)
    }
}

impl std::error::Error for Failed {}

pub type Result<T> = std::result::Result<T, Failed>;

pub fn check(code: i32) -> Result<()> {
    if code < 0 { Err(Failed(code)) } else { Ok(()) }
}

/// A counted reference to a COM object. The debugging interface's objects may
/// be used from any thread.
pub struct Pointer(NonNull<c_void>);

unsafe impl Send for Pointer {}

impl Pointer {
    /// Takes over a reference.
    ///
    /// # Safety
    /// `raw` is null or a COM object.
    pub unsafe fn owned(raw: *mut c_void) -> Result<Self> {
        NonNull::new(raw).map(Self).ok_or(Failed(E_POINTER))
    }

    /// Adds a reference to one that is only lent.
    ///
    /// # Safety
    /// `raw` is null or a COM object.
    pub unsafe fn borrowed(raw: *mut c_void) -> Result<Self> {
        let pointer = std::mem::ManuallyDrop::new(unsafe { Self::owned(raw)? });
        Ok(Self::clone(&pointer))
    }

    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn method(&self, index: usize) -> *const c_void {
        unsafe { *(*self.0.as_ptr().cast::<*const *const c_void>()).add(index) }
    }
}

impl Clone for Pointer {
    fn clone(&self) -> Self {
        unsafe {
            let add: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.method(1));
            add(self.raw());
        }
        Self(self.0)
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.method(2));
            release(self.raw());
        }
    }
}

pub trait Interface: Sized {
    const ID: Guid;
    fn wrap(pointer: Pointer) -> Self;
    fn pointer(&self) -> &Pointer;

    fn cast<T: Interface>(&self) -> Result<T> {
        let pointer = self.pointer();
        let mut found = std::ptr::null_mut();
        unsafe {
            let query: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                std::mem::transmute(pointer.method(0));
            check(query(pointer.raw(), &T::ID, &mut found))?;
            Ok(T::wrap(Pointer::owned(found)?))
        }
    }

    /// Whether both are the same object.
    fn is<T: Interface>(&self, other: &T) -> bool {
        match (self.cast::<Unknown>(), other.cast::<Unknown>()) {
            (Ok(a), Ok(b)) => a.pointer().raw() == b.pointer().raw(),
            _ => false,
        }
    }
}

/// What a method gives through its last parameter.
pub trait Out: Sized {
    type Raw;
    /// # Safety
    /// `raw` came out of a method that succeeded.
    unsafe fn take(raw: Self::Raw) -> Result<Self>;
}

macro_rules! plain {
    ($($kind:ty)*) => { $(
        impl Out for $kind {
            type Raw = Self;
            unsafe fn take(raw: Self) -> Result<Self> { Ok(raw) }
        }
        impl In for $kind {
            type Raw = Self;
            fn give(self) -> Self { self }
        }
    )* };
}

/// What a method takes.
pub trait In {
    type Raw;
    fn give(self) -> Self::Raw;
}

plain!(i32 u32 u64 usize);

impl<T> In for *const T {
    type Raw = Self;
    fn give(self) -> Self {
        self
    }
}

impl<T> In for *mut T {
    type Raw = Self;
    fn give(self) -> Self {
        self
    }
}

impl<T: Interface> In for &T {
    type Raw = *mut c_void;
    fn give(self) -> *mut c_void {
        self.pointer().raw()
    }
}

impl<T: Interface> In for Option<&T> {
    type Raw = *mut c_void;
    fn give(self) -> *mut c_void {
        self.map_or(std::ptr::null_mut(), |it| it.pointer().raw())
    }
}

macro_rules! interface {
    ($name:ident ($a:literal $b:literal $c:literal $d:literal) {
        $( $index:literal $method:ident ( $($arg:ident : $kind:ty),* ) $(-> $out:ty)?; )*
    }) => {
        pub struct $name(Pointer);

        impl Clone for $name {
            fn clone(&self) -> Self { Self(self.0.clone()) }
        }

        impl Interface for $name {
            const ID: Guid = Guid($a, $b, $c, u64::to_be_bytes($d));
            fn wrap(pointer: Pointer) -> Self { Self(pointer) }
            fn pointer(&self) -> &Pointer { &self.0 }
        }

        impl Out for $name {
            type Raw = *mut c_void;
            unsafe fn take(raw: *mut c_void) -> Result<Self> {
                Ok(Self(unsafe { Pointer::owned(raw)? }))
            }
        }

        #[allow(dead_code, clippy::missing_safety_doc)]
        impl $name {
            $( interface!(@ $index $method ( $($arg : $kind),* ) $(-> $out)?); )*
        }
    };
    (@ $index:literal $method:ident ( $($arg:ident : $kind:ty),* )) => {
        pub fn $method(&self $(, $arg: $kind)*) -> Result<()> {
            unsafe {
                let method: unsafe extern "system" fn(*mut c_void $(, <$kind as In>::Raw)*) -> i32 =
                    std::mem::transmute(self.0.method($index));
                check(method(self.0.raw() $(, $arg.give())*))
            }
        }
    };
    (@ $index:literal $method:ident ( $($arg:ident : $kind:ty),* ) -> $out:ty) => {
        pub fn $method(&self $(, $arg: $kind)*) -> Result<$out> {
            unsafe {
                let method: unsafe extern "system" fn(*mut c_void $(, <$kind as In>::Raw)*, *mut <$out as Out>::Raw) -> i32 =
                    std::mem::transmute(self.0.method($index));
                let mut out = MaybeUninit::<<$out as Out>::Raw>::zeroed();
                check(method(self.0.raw() $(, $arg.give())*, out.as_mut_ptr()))?;
                <$out as Out>::take(out.assume_init())
            }
        }
    };
}

interface!(Unknown (0x00000000 0x0000 0x0000 0xC000000000000046) {});

interface!(CorDebug (0x3d6f5f61 0x7538 0x11d3 0x8d5b00104b35e7ef) {
    3 initialize();
    4 terminate();
    5 set_managed_handler(handler: *mut c_void);
    8 debug_active_process(id: u32, native: i32) -> Process;
});

// The first methods are those of ICorDebugController.
interface!(Process (0x3d6f5f64 0x7538 0x11d3 0x8d5b00104b35e7ef) {
    3 stop(timeout: u32);
    4 go_on(out_of_band: i32);
    6 has_queued_callbacks(thread: Option<&Thread>) -> i32;
    7 threads() -> List;
    8 set_all_threads_debug_state(state: i32, except: Option<&Thread>);
    9 detach();
    10 terminate(code: u32);
    15 thread(id: u32) -> Thread;
    21 read_memory(address: u64, size: u32, into: *mut u8) -> usize;
    22 write_memory(address: u64, size: u32, from: *const u8) -> usize;
    24 enable_log_messages(on: i32);
    26 app_domains() -> List;
});

interface!(Process12 (0x4dcd6fb9 0x3cf0 0x43f0 0x9edfe833070fe644) {
    3 async_stack(continuation: u64) -> StackWalk;
});

/// How the runtime names a type.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TypeId(u64, u64);

impl std::fmt::Display for TypeId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:x}:{:x}", self.0, self.1)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapObject {
    pub address: u64,
    pub size: u64,
    pub ty: TypeId,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapInfo {
    pub valid: i32,
    pointer_size: u32,
    heaps: u32,
    concurrent: i32,
    kind: i32,
}

plain!(TypeId HeapInfo);

interface!(Process5 (0x21e9d9c0 0xfcb8 0x11df 0x8cff0800200c9a66) {
    3 heap_info() -> HeapInfo;
    4 heap() -> Heap;
    6 object(address: u64) -> Value;
    10 type_of(id: TypeId) -> Type;
});

interface!(Heap (0x76d7dab8 0xd044 0x11df 0x9a157e29dfd72085) {
    7 next(count: u32, into: *mut HeapObject) -> u32;
});

interface!(DelegateValue (0x3af70cc7 0x6047 0x47f6 0xa5c5090a1a622638) {
    4 function() -> Function;
});

interface!(StackWalk (0xa0647de9 0x55de 0x4816 0x929c385271c64cf7) {
    5 next();
    6 frame() -> Frame;
});

interface!(AppDomain (0x3d6f5f63 0x7538 0x11d3 0x8d5b00104b35e7ef) {
    14 assemblies() -> List;
    19 name_into(size: u32, length: *mut u32, into: *mut u16);
});

impl AppDomain {
    pub fn name(&self) -> Result<String> {
        text(|size, length, into| self.name_into(size, length, into))
    }
}

interface!(AppDomain2 (0x096e81d5 0xecda 0x4202 0x83f5c65980a9ef75) {
    3 array_or_pointer_type(element: u32, rank: u32, of: &Type) -> Type;
});

interface!(Assembly (0xdf59507c 0xd47a 0x459e 0xbce26427eac8fd06) {
    4 app_domain() -> AppDomain;
    5 modules() -> List;
});

interface!(List (0xcc7bcb01 0x8a68 0x11d2 0x983c0000f808342d) {
    6 count() -> u32;
    7 next(count: u32, into: *mut *mut c_void) -> u32;
});

impl List {
    pub fn all<T: Interface>(&self) -> Vec<T> {
        let mut found = Vec::new();
        loop {
            let mut raw = std::ptr::null_mut();
            match self.next(1, &mut raw) {
                Ok(1) => found.extend(unsafe { Pointer::owned(raw) }.map(T::wrap)),
                _ => return found,
            }
        }
    }
}

interface!(Breakpoint (0xcc7bcae8 0x8a68 0x11d2 0x983c0000f808342d) {
    3 activate(on: i32);
});

interface!(FunctionBreakpoint (0xcc7bcae9 0x8a68 0x11d2 0x983c0000f808342d) {
    3 activate(on: i32);
    5 function() -> Function;
    6 offset() -> u32;
});

interface!(Stepper (0xcc7bcaec 0x8a68 0x11d2 0x983c0000f808342d) {
    3 is_active() -> i32;
    4 deactivate();
    5 set_intercept_mask(mask: u32);
    6 set_unmapped_stop_mask(mask: u32);
    7 step(into: i32);
    8 step_range(into: i32, ranges: *const [u32; 2], count: u32);
    9 step_out();
});

interface!(Stepper2 (0xc5b6e9c3 0xe7d1 0x4a8e 0x873b7f047f0706f7) {
    3 set_jmc(on: i32);
});

interface!(Thread (0x938c6d66 0x7fb6 0x4f69 0xb389425b8987329b) {
    4 id() -> u32;
    6 app_domain() -> AppDomain;
    7 set_debug_state(state: i32);
    9 user_state() -> u32;
    10 exception() -> Value;
    12 stepper() -> Stepper;
    13 chains() -> List;
    15 active_frame() -> Frame;
    17 eval() -> Eval;
    18 object() -> Value;
});

interface!(Chain (0xcc7bcaee 0x8a68 0x11d2 0x983c0000f808342d) {
    10 is_managed() -> i32;
    11 frames() -> List;
});

interface!(Frame (0xcc7bcaef 0x8a68 0x11d2 0x983c0000f808342d) {
    5 function() -> Function;
    6 token() -> u32;
    10 stepper() -> Stepper;
});

impl Frame {
    pub fn range(&self) -> Result<(u64, u64)> {
        let (mut start, mut end) = (0u64, 0u64);
        unsafe {
            let method: unsafe extern "system" fn(*mut c_void, *mut u64, *mut u64) -> i32 =
                std::mem::transmute(self.0.method(7));
            check(method(self.0.raw(), &mut start, &mut end))?;
        }
        Ok((start, end))
    }
}

interface!(IlFrame (0x03e26311 0x4f76 0x11d3 0x88c6006097945418) {
    5 function() -> Function;
    12 set_ip(offset: u32);
    14 local(index: u32) -> Value;
    16 argument(index: u32) -> Value;
    19 can_set_ip(offset: u32);
});

pub const MAPPING_NONE: u32 = 4 | 8;

impl IlFrame {
    /// The offset in the method, and how well it is known.
    pub fn ip(&self) -> Result<(u32, u32)> {
        let (mut offset, mut mapping) = (0u32, 0u32);
        unsafe {
            let method: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> i32 =
                std::mem::transmute(self.0.method(11));
            check(method(self.0.raw(), &mut offset, &mut mapping))?;
        }
        Ok((offset, mapping))
    }
}

interface!(IlFrame2 (0x5d88a994 0x6c30 0x479b 0x890fbcef88b129a5) {
    3 remap_function(offset: u32);
    4 type_parameters() -> List;
});

interface!(Function (0xcc7bcaf3 0x8a68 0x11d2 0x983c0000f808342d) {
    3 module() -> Module;
    4 class() -> Class;
    5 token() -> u32;
    6 il_code() -> Code;
    7 native_code() -> Code;
    9 locals_token() -> u32;
    10 current_version() -> u32;
});

interface!(NativeFrame (0x03e26314 0x4f76 0x11d3 0x88c6006097945418) {
    4 code() -> Code;
});

interface!(Function2 (0xef0c490b 0x94c3 0x4e4d 0xb629ddc134c532d8) {
    3 set_jmc(on: i32);
    6 version() -> u32;
});

interface!(Code (0xcc7bcaf4 0x8a68 0x11d2 0x983c0000f808342d) {
    6 size() -> u32;
    7 breakpoint(offset: u32) -> FunctionBreakpoint;
    10 il_to_native(count: u32, got: *mut u32, into: *mut [u32; 3]);
});

impl Code {
    /// Which instructions became which machine code: an offset in the method,
    /// and where its code starts and ends.
    pub fn mapping(&self) -> Result<Vec<[u32; 3]>> {
        let mut count = 0;
        self.il_to_native(0, &mut count, std::ptr::null_mut())?;
        let mut all = vec![[0; 3]; count as usize];
        self.il_to_native(count, &mut count, all.as_mut_ptr())?;
        all.truncate(count as usize);
        Ok(all)
    }
}

interface!(Module (0xdba2d8c1 0xe5c5 0x4069 0x8c1310a7c6abf43d) {
    4 base() -> u64;
    5 assembly() -> Assembly;
    6 name_into(size: u32, length: *mut u32, into: *mut u16);
    9 function(token: u32) -> Function;
    11 class(token: u32) -> Class;
    14 metadata(kind: *const Guid) -> MetaDataImport;
    16 is_dynamic() -> i32;
    18 size() -> u32;
    19 is_in_memory() -> i32;
});

impl Module {
    pub fn name(&self) -> Result<String> {
        text(|size, length, into| self.name_into(size, length, into))
    }
}

interface!(MetaDataImport (0x7dac8207 0xd3ae 0x4c75 0x9b6792801a497d44) {});

interface!(Module2 (0x7fcc5fb5 0x49c0 0x41de 0x99383b88b5b9add7) {
    3 set_jmc(on: i32, count: u32, tokens: *const u32);
    4 apply_changes(metadata_size: u32, metadata: *const u8, il_size: u32, il: *const u8);
    5 set_jit_flags(flags: u32);
});

interface!(Class (0xcc7bcaf5 0x8a68 0x11d2 0x983c0000f808342d) {
    3 module() -> Module;
    4 token() -> u32;
    5 static_field(field: u32, frame: Option<&Frame>) -> Value;
});

interface!(Class2 (0xb008ea8d 0x7ab1 0x43f7 0xbb20fbb5a04038ae) {
    3 parameterized(element: u32, count: u32, types: *const *mut c_void) -> Type;
});

interface!(Type (0xd613f0bb 0xace1 0x4c19 0xbd72e4c08d5da7f5) {
    3 element() -> u32;
    4 class() -> Class;
    5 parameters() -> List;
    6 first_parameter() -> Type;
    8 static_field(field: u32, frame: Option<&Frame>) -> Value;
    9 rank() -> u32;
});

interface!(Eval (0xcc7bcaf6 0x8a68 0x11d2 0x983c0000f808342d) {
    8 is_active() -> i32;
    9 abort();
    10 result() -> Value;
    12 value(element: u32, class: Option<&Class>) -> Value;
});

interface!(Eval2 (0xfb0d9ce7 0xbe66 0x4683 0x9d32a42a04e2fd91) {
    3 call(function: &Function, types: u32, type_args: *const *mut c_void, count: u32, args: *const *mut c_void);
    4 value_for_type(kind: &Type) -> Value;
    5 new_object(constructor: &Function, types: u32, type_args: *const *mut c_void, count: u32, args: *const *mut c_void);
    6 new_object_no_constructor(class: &Class, types: u32, type_args: *const *mut c_void);
    7 new_array(kind: &Type, rank: u32, sizes: *const u32, lows: *const u32);
    8 new_string(text: *const u16, length: u32);
    9 rude_abort();
});

interface!(Value (0xcc7bcaf7 0x8a68 0x11d2 0x983c0000f808342d) {
    3 element() -> u32;
    4 size() -> u32;
    5 address() -> u64;
});

interface!(Value2 (0x5e0b54e7 0xd88a 0x4626 0x9420a691e0a78b49) {
    3 exact_type() -> Type;
});

interface!(GenericValue (0xcc7bcaf8 0x8a68 0x11d2 0x983c0000f808342d) {
    7 get(into: *mut u8);
    8 set(from: *const u8);
});

interface!(ReferenceValue (0xcc7bcaf9 0x8a68 0x11d2 0x983c0000f808342d) {
    7 is_null() -> i32;
    8 get() -> u64;
    9 set(address: u64);
    10 dereference() -> Value;
});

interface!(HeapValue2 (0xe3ac4d6c 0x9cb7 0x43e6 0x96ccb21540e5083c) {
    3 handle(kind: u32) -> HandleValue;
});

// The first methods are those of ICorDebugReferenceValue.
interface!(HandleValue (0x029596e8 0x276b 0x46a1 0x9821732e96bbb00b) {
    7 is_null() -> i32;
    8 get() -> u64;
    10 dereference() -> Value;
    13 dispose();
});

interface!(ObjectValue (0x18ad3d6e 0xb7d2 0x11d2 0xbd040000f80849bd) {
    7 class() -> Class;
    8 field(class: &Class, field: u32) -> Value;
});

interface!(BoxValue (0xcc7bcafc 0x8a68 0x11d2 0x983c0000f808342d) {
    9 object() -> ObjectValue;
});

interface!(StringValue (0xcc7bcafd 0x8a68 0x11d2 0x983c0000f808342d) {
    9 length() -> u32;
    10 text_into(size: u32, length: *mut u32, into: *mut u16);
});

impl StringValue {
    /// The text as UTF-16, cut at `most` units.
    pub fn text(&self, most: u32) -> Result<Vec<u16>> {
        let size = self.length()?.min(most);
        let mut units = vec![0u16; size as usize + 1];
        let mut length = 0;
        // Its own copy is one unit short of what it was given room for.
        self.text_into(size + 1, &mut length, units.as_mut_ptr())?;
        units.truncate(size as usize);
        Ok(units)
    }
}

interface!(ArrayValue (0x0405b0df 0xa660 0x11d2 0xbd020000f80849bd) {
    9 element_kind() -> u32;
    10 rank() -> u32;
    11 count() -> u32;
    12 dimensions(rank: u32, into: *mut u32);
    14 lows(rank: u32, into: *mut u32);
    16 at(position: u32) -> Value;
});

fn text(get: impl Fn(u32, *mut u32, *mut u16) -> Result<()>) -> Result<String> {
    let mut units = vec![0u16; 1024];
    let mut length = 0;
    get(units.len() as u32, &mut length, units.as_mut_ptr())?;
    if length as usize > units.len() {
        units.resize(length as usize, 0);
        get(units.len() as u32, &mut length, units.as_mut_ptr())?;
    }
    units.truncate((length as usize).saturating_sub(1));
    Ok(String::from_utf16_lossy(&units))
}
