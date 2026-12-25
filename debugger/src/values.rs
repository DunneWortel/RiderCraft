//! Values of the program, read so that they outlive its next move, and the
//! running of its methods.

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};

use crate::{
    Message,
    callback::Callback,
    com::{self, Interface as _},
    engine::Engine,
    units::{Field, Method, Ty, prim::*, size_of},
};

/// Keeps an object alive and in reach, wherever the collector moves it.
pub struct Handle(pub com::HandleValue);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.0.dispose();
    }
}

#[derive(Clone)]
pub enum Kind {
    Void,
    Null,
    /// A number, a truth value, a character, an enum's value or a pointer.
    Bits(u64),
    /// Its handle is there if the string is in the program.
    Text(Rc<[u16]>, Option<Rc<Handle>>),
    Object(Rc<Handle>),
    /// The fields by their tokens.
    Struct(Rc<Vec<(Field, Val)>>),
}

#[derive(Clone)]
pub struct Val {
    pub ty: Ty,
    pub kind: Kind,
    /// Where it was read: there it can be changed.
    pub place: Option<Rc<Place>>,
    /// The box it is in.
    pub boxed: Option<Rc<Handle>>,
}

pub enum Place {
    Slot {
        thread: u32,
        frame: usize,
        argument: bool,
        index: u32,
    },
    Field {
        of: Val,
        field: Field,
    },
    Element {
        of: Val,
        index: u32,
    },
    Static(Field),
    /// What a pointer points to.
    Target(Val),
}

impl Val {
    pub fn new(ty: Ty, kind: Kind) -> Self {
        Self { ty, kind, place: None, boxed: None }
    }

    pub fn bits(kind: u8, bits: u64) -> Self {
        Self::new(Ty::Prim(kind), Kind::Bits(bits))
    }

    pub fn bool(value: bool) -> Self {
        Self::bits(BOOL, value as u64)
    }

    pub fn int(value: i32) -> Self {
        Self::bits(I4, value as i64 as u64)
    }

    pub fn null() -> Self {
        Self::new(Ty::Prim(OBJECT), Kind::Null)
    }

    pub fn text(text: &str) -> Self {
        Self::new(Ty::Prim(STRING), Kind::Text(text.encode_utf16().collect(), None))
    }

    pub fn is_null(&self) -> bool {
        matches!(self.kind, Kind::Null)
    }

    pub fn as_bits(&self) -> Option<u64> {
        match self.kind {
            Kind::Bits(bits) => Some(bits),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<String> {
        match &self.kind {
            Kind::Text(text, _) => Some(String::from_utf16_lossy(text)),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        (self.ty == Ty::Prim(BOOL)).then(|| self.as_bits()).flatten().map(|bits| bits != 0)
    }

    pub fn as_int(&self) -> Option<i64> {
        match self.ty {
            Ty::Prim(CHAR..=U8) => self.as_bits().map(|bits| bits as i64),
            _ => None,
        }
    }

    pub fn handle(&self) -> Option<&Rc<Handle>> {
        match &self.kind {
            Kind::Object(handle) | Kind::Text(_, Some(handle)) => Some(handle),
            _ => self.boxed.as_ref(),
        }
    }

    /// The value without the place it came from.
    pub fn loose(mut self) -> Self {
        self.place = None;
        self
    }
}

/// An argument that is ready to be passed.
pub enum Arg {
    Null,
    Bits(u8, u64),
    Handle(Rc<Handle>),
    Place(Rc<Place>),
    /// The only element of an array that was made for it.
    /// What is in a box.
    Boxed(Rc<Handle>),
    /// The first item of an array.
    Held(Rc<Handle>),
}

/// Strings longer than this are cut.
const MAX_TEXT: u32 = 1 << 20;

impl Engine {
    // Reading

    pub fn read(&self, value: &com::Value) -> Result<Val> {
        let element = value.element()? as u8;
        match element {
            0x10 => {
                let to = value.cast::<com::ReferenceValue>()?;
                ensure!(to.is_null()? == 0, "a reference to nothing");
                self.read(&to.dereference()?)
            }
            0x0E | 0x12 | 0x14 | 0x1C | 0x1D => match value.cast::<com::ReferenceValue>() {
                Ok(reference) if reference.is_null()? != 0 => {
                    let ty = value.cast::<com::Value2>().and_then(|v| v.exact_type());
                    let ty = ty.ok().and_then(|ty| self.units.from_com(&ty).ok());
                    Ok(Val::new(ty.unwrap_or(Ty::Prim(OBJECT)), Kind::Null))
                }
                Ok(reference) => self.read_object(&reference.dereference()?),
                Err(_) => {
                    // An object by its address. The runtime leaves out how
                    // long a string is, unless it is reached from a reference.
                    let handle = Handle(value.cast::<com::HeapValue2>()?.handle(1)?);
                    self.read_object(&handle.0.dereference()?)
                }
            },
            _ => {
                let ty = match element {
                    BOOL..=R8 | INTPTR | UINTPTR => Ty::Prim(element),
                    _ => self.units.from_com(&value.cast::<com::Value2>()?.exact_type()?)?,
                };
                self.read_plain(value, ty)
            }
        }
    }

    fn read_object(&self, object: &com::Value) -> Result<Val> {
        let handle = object.cast::<com::HeapValue2>().and_then(|heap| heap.handle(1));
        let handle = Rc::new(Handle(handle?));
        if let Ok(text) = object.cast::<com::StringValue>() {
            let text: Rc<[u16]> = text.text(MAX_TEXT)?.into();
            return Ok(Val::new(Ty::Prim(STRING), Kind::Text(text, Some(handle))));
        }
        let ty = self.units.from_com(&object.cast::<com::Value2>()?.exact_type()?)?;
        if let Ok(boxed) = object.cast::<com::BoxValue>() {
            let mut val = self.read_plain(&boxed.object()?.cast()?, ty)?;
            val.boxed = Some(handle);
            return Ok(val);
        }
        Ok(Val::new(ty, Kind::Object(handle)))
    }

    /// Reads what is not a reference.
    fn read_plain(&self, value: &com::Value, ty: Ty) -> Result<Val> {
        let number = match &ty {
            Ty::Prim(kind) => Some(*kind),
            Ty::Pointer(_) | Ty::Function => Some(UINTPTR),
            _ if self.units.is_enum(&ty) => self.units.underlying(&ty),
            _ => None,
        };
        if let Some(kind) = number {
            let size = value.size()? as usize;
            ensure!(size <= 8, "a value of {size} bytes");
            if let Ty::Pointer(_) = ty
                && let Ok(pointer) = value.cast::<com::ReferenceValue>()
            {
                return Ok(Val::new(ty, Kind::Bits(pointer.get()?)));
            }
            let mut bytes = [0; 8];
            value.cast::<com::GenericValue>()?.get(bytes.as_mut_ptr())?;
            return Ok(Val::new(ty, Kind::Bits(crate::units::read_bits(kind, &bytes))));
        }
        let object = value.cast::<com::ObjectValue>()?;
        let class = object.class()?;
        let mut fields = Vec::new();
        for field in self.units.fields(&ty).into_iter().filter(|field| !field.is_static()) {
            let val = match object.field(&class, field.token).map_err(Into::into).and_then(|value| self.read(&value)) {
                Ok(val) => val,
                Err(error) => {
                    log::debug!("{}: {error:#}", field.name);
                    Val::new(field.ty.clone(), Kind::Void)
                }
            };
            fields.push((field, val));
        }
        Ok(Val::new(ty, Kind::Struct(Rc::new(fields))))
    }

    /// The value at a place now.
    pub fn at(&self, place: Place) -> Result<Val> {
        self.again(&Rc::new(place))
    }

    pub fn again(&self, place: &Rc<Place>) -> Result<Val> {
        let mut val = match (self.fetch(place), &**place) {
            (Ok(value), _) => self.read(&value)?,
            (Err(error), Place::Field { field, .. } | Place::Static(field))
                if error.downcast_ref() == Some(&com::Failed(com::NEW_FIELD)) =>
            {
                self.zero(&field.ty)
            }
            (Err(error), _) => return Err(error),
        };
        // An interface or a base class says less than the value itself, but
        // for a null it is all there is.
        if val.is_null() {
            match &**place {
                Place::Field { field, .. } | Place::Static(field) => val.ty = field.ty.clone(),
                _ => {}
            }
        }
        val.place = Some(place.clone());
        Ok(val)
    }

    /// What a field holds before anything is put in it.
    fn zero(&self, ty: &Ty) -> Val {
        let kind = match ty {
            Ty::Prim(BOOL..=R8 | INTPTR | UINTPTR) | Ty::Pointer(_) | Ty::Function => Kind::Bits(0),
            _ if self.units.is_enum(ty) => Kind::Bits(0),
            _ if ty.is_value() => {
                let fields = self.units.fields(ty).into_iter().filter(|field| !field.is_static());
                Kind::Struct(Rc::new(fields.map(|field| (field.clone(), self.zero(&field.ty))).collect()))
            }
            _ => Kind::Null,
        };
        Val::new(ty.clone(), kind)
    }

    pub fn fetch(&self, place: &Place) -> Result<com::Value> {
        Ok(match place {
            Place::Slot { thread, frame, argument, index } => {
                let frame = self.frame(*thread, *frame)?.cast::<com::IlFrame>()?;
                match argument {
                    true => frame.argument(*index)?,
                    false => frame.local(*index)?,
                }
            }
            Place::Field { of, field } => {
                let object = match (&of.kind, &of.place) {
                    (Kind::Struct(_), Some(place)) if of.boxed.is_none() => dereference(self.fetch(place)?)?,
                    _ => inside(of.handle().context("not in the program")?)?,
                };
                let object = object.cast::<com::ObjectValue>()?;
                object.field(&self.units.all[field.unit].com.class(self.owner_token(field)?)?, field.token)?
            }
            Place::Element { of, index } => {
                let array = inside(of.handle().context("not in the program")?)?;
                array.cast::<com::ArrayValue>()?.at(*index)?
            }
            Place::Target(pointer) => {
                ensure!(pointer.as_bits() != Some(0), "System.NullReferenceException: the pointer is null");
                let place = pointer.place.as_ref().context("the pointer is not in the program")?;
                self.fetch(place)?.cast::<com::ReferenceValue>()?.dereference()?
            }
            Place::Static(field) => {
                let frame = self.focus.and_then(|(thread, _)| self.frame(thread, 0).ok());
                let domain = self.domain()?;
                let owner = self.units.to_com(&field.owner, &domain)?;
                owner.static_field(field.token, frame.as_ref())?
            }
        })
    }

    fn owner_token(&self, field: &Field) -> Result<u32> {
        self.units.definition(&field.owner).map(|(_, token)| token).context("the type is not loaded")
    }

    /// A field of an object or a struct.
    pub fn field_of(&self, of: &Val, field: &Field) -> Result<Val> {
        if let Kind::Struct(fields) = &of.kind {
            let found = fields.iter().find(|(f, _)| f.token == field.token && f.unit == field.unit);
            let mut val = found.context("no such field")?.1.clone();
            ensure!(!matches!(val.kind, Kind::Void), "the value is not available");
            if of.place.is_some() || of.boxed.is_some() {
                val.place = Some(Rc::new(Place::Field { of: of.clone(), field: field.clone() }));
            }
            return Ok(val);
        }
        self.at(Place::Field { of: of.clone(), field: field.clone() })
    }

    /// A field by its name, without asking whether it may be used.
    pub fn named_field(&self, of: &Val, name: &str) -> Result<Val> {
        let field = self.units.field(&of.ty, name).with_context(|| format!("no field {name}"))?;
        self.field_of(of, &field)
    }

    pub fn static_field(&mut self, field: &Field) -> Result<Val> {
        if field.is_const() {
            let meta = self.units.meta(field.unit);
            let (kind, value) = meta.constant(field.token).context("a constant without a value")?;
            return Ok(constant(kind, value, field.ty.clone()));
        }
        match self.at(Place::Static(field.clone())) {
            // It may be empty because the type has not been used yet.
            Ok(val)
                if self.may_run
                    && (val.is_null() || val.as_bits() == Some(0))
                    && !self.set_up.contains(&field.owner) =>
            {
                self.set_up.push(field.owner.clone());
                let has = !self.units.methods(&field.owner, ".cctor").is_empty();
                match has && self.set_up(&field.owner).is_ok() {
                    true => self.at(Place::Static(field.clone())),
                    false => Ok(val),
                }
            }
            Ok(val) => Ok(val),
            Err(first) => {
                // The type has not been used yet: let it set itself up.
                self.set_up(&field.owner).map_err(|_| first)?;
                self.at(Place::Static(field.clone()))
            }
        }
    }

    fn set_up(&mut self, ty: &Ty) -> Result<()> {
        let kind = self.type_object(ty)?;
        let handle = self.property_of(&kind, "TypeHandle")?;
        let helpers = self.units.find_ty("System.Runtime.CompilerServices.RuntimeHelpers", Vec::new())?;
        let methods = self.units.methods(&helpers, "RunClassConstructor");
        let method = methods.iter().find(|method| method.signature.params == [handle.ty.clone()]);
        let method = method.context("no way to set the type up")?;
        self.call(method, &[], &[handle]).map(drop)
    }

    /// The `System.Type` for a type.
    pub fn type_object(&mut self, ty: &Ty) -> Result<Val> {
        let object = self.units.find_ty("System.Object", Vec::new())?;
        let method = self.units.methods(&object, "GetType").into_iter().next().context("no GetType")?;
        if matches!(ty, Ty::Class { value: true, .. }) {
            let blank = self.blank(ty)?;
            return self.call(&method, &[], &[blank]);
        }
        // An empty array knows what it is made for.
        let of = self.new_array(ty, 0)?;
        let array = self.call(&method, &[], &[of])?;
        self.call_named(&array, "GetElementType", &[])
    }

    /// Length and dimensions of an array.
    pub fn array(&self, of: &Val) -> Result<(u32, Vec<u32>, Vec<i32>)> {
        let array = inside(of.handle().context("not an array")?)?.cast::<com::ArrayValue>()?;
        let rank = array.rank()?;
        let mut sizes = vec![0; rank as usize];
        array.dimensions(rank, sizes.as_mut_ptr())?;
        let mut lows = vec![0u32; rank as usize];
        if array.lows(rank, lows.as_mut_ptr()).is_err() {
            lows.fill(0);
        }
        Ok((array.count()?, sizes, lows.into_iter().map(|low| low as i32).collect()))
    }

    pub fn element(&self, of: &Val, index: u32) -> Result<Val> {
        let mut val = self.at(Place::Element { of: of.clone(), index })?;
        if let (true, Ty::Array(ty, _)) = (val.is_null(), &of.ty) {
            val.ty = (**ty).clone();
        }
        Ok(val)
    }

    /// Where the object is right now.
    pub fn address(&self, val: &Val) -> Option<u64> {
        val.handle()?.0.get().ok()
    }

    pub fn domain(&self) -> Result<com::AppDomain> {
        let process = self.process.as_ref().context("the program is not running")?;
        process.app_domains()?.all::<com::AppDomain>().into_iter().next().context("no application domain")
    }

    // Writing

    /// Puts a value, already of the right type, in a place.
    pub fn store(&mut self, place: &Place, val: &Val) -> Result<()> {
        let val = match &val.kind {
            Kind::Text(_, None) => &self.in_program(val)?,
            Kind::Bits(_) | Kind::Struct(_) if val.boxed.is_none() && !self.holds_values(place) => &self.in_box(val)?,
            _ => val,
        };
        let to = dereference(self.fetch(place)?)?;
        self.write(&to, val)
    }

    fn holds_values(&self, place: &Place) -> bool {
        let value = self.fetch(place).and_then(dereference);
        value.and_then(|value| Ok(value.element()?)).is_ok_and(|e| !matches!(e, 0x0E | 0x12 | 0x14 | 0x1C | 0x1D))
    }

    fn write(&self, to: &com::Value, val: &Val) -> Result<()> {
        if let Ok(reference) = to.cast::<com::ReferenceValue>() {
            let address = match &val.kind {
                Kind::Null => 0,
                Kind::Bits(bits) if val.boxed.is_none() => *bits,
                _ => self.address(val).context("the value is not in the program")?,
            };
            return Ok(reference.set(address)?);
        }
        match &val.kind {
            Kind::Bits(bits) => Ok(to.cast::<com::GenericValue>()?.set(bits.to_le_bytes().as_ptr())?),
            Kind::Struct(fields) => {
                let object = to.cast::<com::ObjectValue>()?;
                let class = object.class()?;
                for (field, val) in fields.iter() {
                    self.write(&dereference(object.field(&class, field.token)?)?, val)?;
                }
                Ok(())
            }
            _ => bail!("the value does not fit"),
        }
    }

    // Making values

    /// The value as an object the program can use.
    pub fn in_program(&mut self, val: &Val) -> Result<Val> {
        match &val.kind {
            Kind::Text(text, None) => {
                let text = text.clone();
                let made = self.run(|eval| eval.cast::<com::Eval2>()?.new_string(text.as_ptr(), text.len() as u32))?;
                Ok(Val { ty: val.ty.clone(), ..made })
            }
            Kind::Bits(_) | Kind::Struct(_) if val.boxed.is_none() => self.in_box(val),
            _ => Ok(val.clone()),
        }
    }

    fn in_box(&mut self, val: &Val) -> Result<Val> {
        if let Some(inner) = self.units.nullable(&val.ty) {
            return match self.nullable_value(val)? {
                Some(value) => self.in_box(&value),
                None => Ok(Val::new(inner, Kind::Null)),
            };
        }
        let boxed = self.blank(&val.ty)?.boxed.context("no box was made")?;
        self.write(&inside(&boxed)?, val)?;
        Ok(Val { boxed: Some(boxed), place: None, ..val.clone() })
    }

    /// A zero of a value type in a box.
    fn blank(&mut self, ty: &Ty) -> Result<Val> {
        let (unit, token) = self.units.definition(ty).context("the type is not loaded")?;
        let class = self.units.all[unit].com.class(token)?;
        let domain = self.domain()?;
        let args = ty.args().iter().map(|ty| self.units.to_com(ty, &domain)).collect::<Result<Vec<_>>>()?;
        let raw: Vec<_> = args.iter().map(|arg| arg.pointer().raw()).collect();
        self.run(|eval| eval.cast::<com::Eval2>()?.new_object_no_constructor(&class, raw.len() as u32, raw.as_ptr()))
    }

    pub fn new_array(&mut self, of: &Ty, length: u32) -> Result<Val> {
        if matches!(of, Ty::Class { value: true, .. }) {
            // The runtime makes no arrays of these for a debugger.
            let kind = self.type_object(of)?;
            let array = self.units.find_ty("System.Array", Vec::new())?;
            let wanted = [Ty::Prim(I4)];
            let methods = self.units.methods(&array, "CreateInstance");
            let method = methods.into_iter().find(|method| method.signature.params[1..] == wanted);
            return self.call(&method.context("no way to make an array")?, &[], &[kind, Val::int(length as i32)]);
        }
        let of = self.units.to_com(of, &self.domain()?)?;
        self.run(|eval| eval.cast::<com::Eval2>()?.new_array(&of, 1, &length, &0))
    }

    /// The value in a `T?` that has one. Not for other types.
    pub fn nullable_value(&self, val: &Val) -> Result<Option<Val>> {
        let Kind::Struct(fields) = &val.kind else {
            return Ok(if val.is_null() { None } else { Some(val.clone()) });
        };
        ensure!(fields.len() == 2, "not a nullable value");
        Ok((fields[0].1.as_bits() == Some(1)).then(|| fields[1].1.clone().loose()))
    }

    /// The zero of a type.
    pub fn default_of(&mut self, ty: &Ty) -> Result<Val> {
        Ok(match ty {
            Ty::Prim(BOOL..=R8 | INTPTR | UINTPTR) | Ty::Pointer(_) | Ty::Function => {
                Val::new(ty.clone(), Kind::Bits(0))
            }
            _ if self.units.is_enum(ty) => Val::new(ty.clone(), Kind::Bits(0)),
            _ if ty.is_value() => Val { boxed: None, ..self.blank(ty)?.loose() },
            _ => Val::new(ty.clone(), Kind::Null),
        })
    }

    // Running methods

    fn prepare(&mut self, val: &Val, wanted: &Ty) -> Result<Arg> {
        if let Ty::Ref(_) = wanted {
            if let Some(place) = &val.place {
                return Ok(Arg::Place(place.clone()));
            }
            return self.held(val, wanted.unref());
        }
        if let Ty::Pointer(_) = wanted {
            return Ok(Arg::Bits(UINTPTR, val.as_bits().context("not a pointer")?));
        }
        if !wanted.is_value() {
            return Ok(match val.kind {
                Kind::Null => Arg::Null,
                _ => match self.in_program(val)?.handle() {
                    Some(handle) => Arg::Handle(handle.clone()),
                    None => Arg::Null,
                },
            });
        }
        match (&val.kind, wanted) {
            (Kind::Bits(bits), Ty::Prim(kind)) => Ok(Arg::Bits(*kind, *bits)),
            _ => self.held(val, wanted),
        }
    }

    /// Puts a value into an object of its own, where a method can find it.
    fn held(&mut self, val: &Val, ty: &Ty) -> Result<Arg> {
        if matches!(ty, Ty::Class { value: true, .. }) {
            let boxed = self.blank(ty)?.boxed.context("no box was made")?;
            if !val.is_null() {
                self.write(&inside(&boxed)?, val)?;
            }
            return Ok(Arg::Boxed(boxed));
        }
        let array = self.new_array(ty, 1)?;
        if !val.is_null() {
            self.store(&Place::Element { of: array.clone(), index: 0 }, val)?;
        }
        Ok(Arg::Held(array.handle().context("no array")?.clone()))
    }

    /// Calls a method. For one that is not static the object comes first.
    pub fn call(&mut self, method: &Method, types: &[Ty], args: &[Val]) -> Result<Val> {
        self.call_with(method, types, args, false)
    }

    pub fn construct(&mut self, constructor: &Method, args: &[Val]) -> Result<Val> {
        self.call_with(constructor, &[], args, true)
    }

    fn call_with(&mut self, method: &Method, types: &[Ty], args: &[Val], new: bool) -> Result<Val> {
        let shape = method.signature.clone();
        let mut ready = Vec::new();
        let mut args = args.iter();
        if !shape.is_static && !new {
            let this = args.next().context("no object to call it on")?;
            // The runtime wants numbers in a box.
            let is_number = matches!(this.ty, Ty::Prim(kind) if kind != STRING && kind != OBJECT);
            ready.push(match method.owner.is_value() && !is_number {
                true => match (&this.boxed, &this.place) {
                    (Some(boxed), _) => Arg::Handle(boxed.clone()),
                    (_, Some(place)) => Arg::Place(place.clone()),
                    _ => self.held(this, &method.owner)?,
                },
                false => match self.prepare(this, &Ty::Prim(OBJECT))? {
                    Arg::Null => bail!("the object is null"),
                    arg => arg,
                },
            });
        }
        ensure!(args.len() == shape.params.len(), "wrong number of arguments");
        for (val, wanted) in args.zip(&shape.params) {
            ready.push(self.prepare(val, &wanted.with(&[], types))?);
        }
        let domain = self.domain()?;
        let all = method.owner.args().iter().chain(types);
        let types = all.map(|ty| self.units.to_com(ty, &domain)).collect::<Result<Vec<_>>>()?;
        let types: Vec<(com::Type, _)> = types.into_iter().map(|ty| (ty.clone(), ty.pointer().raw())).collect();
        let types: (Vec<_>, Vec<_>) = types.into_iter().unzip();
        let function = self.units.all[method.unit].com.function(method.token)?;
        let mut values = Vec::new();
        let eval = self.thread()?.eval()?;
        for arg in &ready {
            values.push(match arg {
                Arg::Null => eval.value(0x12, None)?,
                Arg::Bits(kind, bits) => {
                    let value = eval.value(*kind as u32, None)?;
                    value.cast::<com::GenericValue>()?.set(bits.to_le_bytes().as_ptr())?;
                    value
                }
                Arg::Boxed(boxed) => inside(boxed)?,
                Arg::Handle(handle) => handle.0.cast()?,
                Arg::Place(place) => dereference(self.fetch(place)?)?,
                Arg::Held(array) => inside(array)?.cast::<com::ArrayValue>()?.at(0)?,
            });
        }
        let raw: Vec<_> = values.iter().map(|value| value.pointer().raw()).collect();
        let result = self.run_with(eval, |eval| {
            let eval = eval.cast::<com::Eval2>()?;
            let (types, args) = (&types.1, &raw);
            let (count, types) = (types.len() as u32, types.as_ptr());
            match new {
                true => eval.new_object(&function, count, types, args.len() as u32, args.as_ptr()),
                false => eval.call(&function, count, types, args.len() as u32, args.as_ptr()),
            }
        });
        let mut result = result?;
        if result.is_null() {
            result.ty = shape.returns.clone();
        }
        Ok(result)
    }

    /// Calls the nearest method with a name and as many parameters.
    pub fn call_named(&mut self, of: &Val, name: &str, args: &[Val]) -> Result<Val> {
        let mut found = self.units.line(&of.ty).into_iter().flat_map(|ty| self.units.methods(&ty, name));
        let found = found.find(|m| m.signature.params.len() == args.len() && !m.signature.is_static);
        let method = found.with_context(|| format!("no method {name}"))?;
        let args: Vec<Val> = [of.clone()].into_iter().chain(args.iter().cloned()).collect();
        self.call(&method, &[], &args)
    }

    pub fn property_of(&mut self, of: &Val, name: &str) -> Result<Val> {
        let property = self.units.property(&of.ty, name).with_context(|| format!("no property {name}"))?;
        let getter = property.getter.context("the property cannot be read")?;
        let args = if getter.signature.is_static { vec![] } else { vec![of.clone()] };
        self.call(&getter, &[], &args)
    }

    pub fn thread(&self) -> Result<com::Thread> {
        let (thread, _) = self.focus.context("the program is running")?;
        Ok(self.process.as_ref().context("the program is not running")?.thread(thread)?)
    }

    fn run(&mut self, start: impl FnOnce(&com::Eval) -> com::Result<()>) -> Result<Val> {
        let eval = self.thread()?.eval()?;
        self.run_with(eval, start)
    }

    /// Lets the program run something on the current thread and waits for it.
    fn run_with(&mut self, eval: com::Eval, start: impl FnOnce(&com::Eval) -> com::Result<()>) -> Result<Val> {
        ensure!(self.may_run, "this would run code of the program");
        let thread = self.thread()?;
        let process = self.process.clone().context("the program is not running")?;
        start(&eval)?;
        // A thread that holds a lock the method needs gets its chance later.
        let _ = process.set_all_threads_debug_state(1, Some(&thread));
        let began = Instant::now();
        let (mut alone, mut aborted) = (true, false);
        self.go_on()?;
        let failed = loop {
            let left = if alone { 1000 } else { 5000 };
            let left = Duration::from_millis(left).saturating_sub(began.elapsed()).max(Duration::from_millis(1));
            let message = match self.queue.recv_timeout(left) {
                Ok(message) => message,
                Err(_) if alone => {
                    alone = false;
                    process.stop(0)?;
                    let _ = process.set_all_threads_debug_state(0, None);
                    self.go_on()?;
                    continue;
                }
                Err(_) if !aborted => {
                    aborted = true;
                    process.stop(0)?;
                    if eval.abort().is_err() {
                        let _ = eval.cast::<com::Eval2>().and_then(|eval| eval.rude_abort());
                    }
                    self.go_on()?;
                    continue;
                }
                Err(_) if began.elapsed() < Duration::from_secs(15) => continue,
                Err(_) => bail!("the program does not come back from the call"),
            };
            match message {
                Message::Callback(Callback::Evaluated { failed, eval: which }) if which.is(&eval) => break failed,
                Message::Callback(callback) => self.while_running(callback)?,
                Message::Output(name, text) => self.output(name, &text),
                message => self.later.push_back(message),
            }
        };
        self.forget_frames();
        let _ = process.set_all_threads_debug_state(0, None);
        if aborted {
            bail!("it took too long");
        }
        let result = match eval.result() {
            Ok(result) => self.read(&result)?,
            Err(_) => Val::new(Ty::Prim(VOID), Kind::Void),
        };
        if !failed {
            return Ok(result);
        }
        let kind = self.units.name(&result.ty);
        let message = self.named_field(&result, "_message").ok().and_then(|message| message.as_text());
        self.failure = Some(result);
        Err(match message {
            Some(message) => anyhow!("{kind}: {message}"),
            None => anyhow!("{kind}"),
        })
    }
}

/// A constant of the metadata.
pub fn constant(kind: u8, value: &[u8], ty: Ty) -> Val {
    match kind {
        STRING => {
            let text: Vec<u16> =
                value.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
            Val::new(ty, Kind::Text(text.into(), None))
        }
        0x12 => Val::new(ty, Kind::Null),
        kind => {
            let value = value.get(..size_of(kind)).unwrap_or_default();
            Val::new(ty, Kind::Bits(crate::units::read_bits(kind, value)))
        }
    }
}

/// The object a handle keeps, or the value in the box.
fn inside(handle: &Handle) -> Result<com::Value> {
    let object = handle.0.dereference()?;
    match object.cast::<com::BoxValue>() {
        Ok(boxed) => Ok(boxed.object()?.cast()?),
        Err(_) => Ok(object),
    }
}

/// What a `ref` refers to; other values as they are.
fn dereference(value: com::Value) -> Result<com::Value> {
    match value.element()? {
        0x10 => Ok(value.cast::<com::ReferenceValue>()?.dereference()?),
        _ => Ok(value),
    }
}
