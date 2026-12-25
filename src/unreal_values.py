"""Shows Unreal Engine's strings, names, containers and objects in LLDB.

The engine's own script asks the compiler's templates for their arguments,
which programs built by Microsoft's compiler do not have. This one reads them
from the names of the types.
"""

import lldb

MOST = 1000  # Characters of a string that are shown.
PLAIN = {
    "int": lldb.eBasicTypeInt,
    "unsigned int": lldb.eBasicTypeUnsignedInt,
    "float": lldb.eBasicTypeFloat,
    "double": lldb.eBasicTypeDouble,
    "bool": lldb.eBasicTypeBool,
    "char": lldb.eBasicTypeChar,
    "signed char": lldb.eBasicTypeSignedChar,
    "unsigned char": lldb.eBasicTypeUnsignedChar,
    "short": lldb.eBasicTypeShort,
    "unsigned short": lldb.eBasicTypeUnsignedShort,
    "wchar_t": lldb.eBasicTypeWChar,
    "char16_t": lldb.eBasicTypeChar16,
    "long": lldb.eBasicTypeLong,
    "unsigned long": lldb.eBasicTypeUnsignedLong,
    "long long": lldb.eBasicTypeLongLong,
    "__int64": lldb.eBasicTypeLongLong,
    "unsigned long long": lldb.eBasicTypeUnsignedLongLong,
    "unsigned __int64": lldb.eBasicTypeUnsignedLongLong,
    "void": lldb.eBasicTypeVoid,
}


def arguments(name):
    """`TMap<FName,TArray<int,A> >` has `FName` and `TArray<int,A>`."""
    start = name.find("<")
    found, depth, word = [], 0, ""
    for c in name[start + 1:] if start >= 0 else "":
        if c == ">" and depth == 0:
            break
        if c == "," and depth == 0:
            found.append(word.strip())
            word = ""
            continue
        depth += {"<": 1, "(": 1, ">": -1, ")": -1}.get(c, 0)
        word += c
    if word.strip():
        found.append(word.strip())
    return found


def named(target, name):
    name = name.strip()
    if name.endswith("*"):
        inner = named(target, name[:-1])
        return inner and inner.GetPointerType()
    for word in ("const ", "class ", "struct ", "enum "):
        name = name.removeprefix(word)
    name = name.removesuffix(" const").removesuffix("const") if name.endswith("const") else name
    if name in PLAIN:
        return target.GetBasicType(PLAIN[name])
    # Compilers differ in where they put spaces.
    tight = name.replace(", ", ",").replace("> >", ">>").replace("> >", ">>")
    for spelled in (name, tight, tight.replace(">>", "> >").replace(">>", "> >"), tight.replace(",", ", ")):
        found = target.FindFirstType(spelled)
        if found.IsValid():
            return found
    return None


def argument(value, index):
    kind = value.GetType().GetCanonicalType().GetUnqualifiedType()
    if kind.IsReferenceType():
        kind = kind.GetDereferencedType()
    if kind.IsPointerType():
        kind = kind.GetPointeeType()
    if kind.GetNumberOfTemplateArguments() > index:
        found = kind.GetTemplateArgumentType(index)
        if found.IsValid():
            return found
    names = arguments(kind.GetName())
    return named(value.GetTarget(), names[index]) if index < len(names) else None


def member(value, *path):
    value = value.GetNonSyntheticValue()
    for name in path:
        value = value.GetChildMemberWithName(name).GetNonSyntheticValue()
    return value


def number(value, *path):
    return member(value, *path).GetValueAsUnsigned(0)


def read(value, address, size):
    error = lldb.SBError()
    data = value.GetProcess().ReadMemory(address, size, error) if address and size > 0 else b""
    return data if error.Success() and data else b""


def integer(value, address, size):
    return int.from_bytes(read(value, address, size), "little")


def shared(value, name):
    """Each module has these, so that debuggers find them without the engine's symbols."""
    module = value.GetFrame().GetModule()
    for place in (module, value.GetTarget()):
        found = place.FindFirstGlobalVariable(value.GetTarget(), name) if place is module else place.FindFirstGlobalVariable(name)
        if found.IsValid():
            return found
    return None


# Strings and names


def quoted(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\r", "\\r").replace("\n", "\\n") + '"'


def string(value, _):
    count = member(value, "Data", "ArrayNum").GetValueAsSigned(0)
    if not 0 <= count < 1 << 30:
        return "invalid"
    start = number(value, "Data", "AllocatorInstance", "Data")
    size = 1 if "Ansi" in value.GetTypeName() or "Utf8" in value.GetTypeName() else 2
    shown = min(count - 1, MOST)
    text = read(value, start, shown * size).decode("utf-8" if size == 1 else "utf-16-le", "replace")
    return quoted(text) + ("…" if count - 1 > MOST else "")


def stride(value, block, start):
    """What names are aligned to, which differs between engines: the first two
    are always the same."""
    for step in (2, 4, 8):
        second = block + (start + 2 + len("None") + step - 1) // step * step
        if read(value, second + start + 2, 12) == b"ByteProperty":
            return step
    return 4 if start else 2


def name_of(value):
    shown = member(value, "DisplayIndex", "Value")
    keeps_case = shown.IsValid()
    index = (shown if keeps_case else member(value, "ComparisonIndex", "Value")).GetValueAsUnsigned(0)
    blocks = shared(value, "GNameBlocksDebug")
    if blocks is None:
        return None
    pointer = value.GetProcess().GetAddressByteSize()
    blocks = blocks.GetValueAsUnsigned(0)
    first, block = integer(value, blocks, pointer), integer(value, blocks + (index >> 16) * pointer, pointer)
    # An entry starts with what it is without its case, if that is kept.
    start = 4 if keeps_case else 0
    entry = block + (index & 0xFFFF) * stride(value, first, start) + start
    header = integer(value, entry, 2)
    wide, length = header & 1, header >> 1 if keeps_case else header >> 6
    if not block or not 0 < length <= 1024:
        return None
    text = read(value, entry + 2, length * (2 if wide else 1)).decode("utf-16-le" if wide else "latin-1", "replace")
    after = number(value, "Number")
    return f"{text}_{after - 1}" if after else text


def name(value, _):
    found = name_of(value)
    return "unknown" if found is None else quoted(found)


# Objects


def is_object(kind, _):
    """Whether a type has UObjectBase below it."""
    if kind.IsReferenceType():
        kind = kind.GetDereferencedType()
    if kind.IsPointerType():
        kind = kind.GetPointeeType()
    kind = kind.GetCanonicalType().GetUnqualifiedType()
    # Nearly all others stop here.
    if (kind.GetName() or " ")[0] not in "UA":
        return False
    for _ in range(30):
        if kind.GetName() == "UObjectBase":
            return True
        if not kind.GetNumberOfDirectBaseClasses():
            return False
        kind = kind.GetDirectBaseClassAtIndex(0).GetType()
    return False


def object_name(value, _):
    if value.GetType().IsPointerType() and not value.GetValueAsUnsigned(0):
        return "nullptr"
    kept = member(value, "NamePrivate")
    # Since 5.8 the name shares its place with a number.
    inner = member(kept, "Name")
    found = name_of(inner if inner.IsValid() else kept)
    return "unnamed" if found is None else quoted(found)


def pointed(value):
    """The object that a TObjectPtr or a weak pointer means."""
    kind, address = argument(value, 0), 0
    serial = member(value, "ObjectSerialNumber")
    serial = serial if serial.IsValid() else member(value, "WeakPtr", "ObjectSerialNumber")
    if serial.IsValid():
        objects = shared(value, "GObjectArrayForDebugVisualizers")
        index = member(value, "ObjectIndex")
        index = (index if index.IsValid() else member(value, "WeakPtr", "ObjectIndex")).GetValueAsUnsigned(0)
        if serial.GetValueAsUnsigned(0) and objects is not None:
            # A reference to a pointer.
            chunks = member(objects.Dereference().Dereference(), "Objects")
            item = chunks.GetType().GetPointeeType().GetPointeeType()
            pointer = value.GetProcess().GetAddressByteSize()
            chunk = integer(value, chunks.GetValueAsUnsigned(0) + (index >> 16) * pointer, pointer)
            item = value.CreateValueFromAddress("item", chunk + (index & 0xFFFF) * item.GetByteSize(), item)
            if number(item, "SerialNumber") == serial.GetValueAsUnsigned(0):
                address = number(item, "Object")
    else:
        address = integer(value, value.GetLoadAddress(), value.GetProcess().GetAddressByteSize())
        # The lowest bit says that it is not loaded yet.
        address = 0 if address & 1 else address
    return value.CreateValueFromAddress("Object", address, kind) if kind and address else None


def pointer(value, _):
    found = pointed(value)
    if found is not None:
        return object_name(found, _)
    serial = number(value, "ObjectSerialNumber") or number(value, "WeakPtr", "ObjectSerialNumber")
    handle = integer(value, value.GetLoadAddress(), value.GetProcess().GetAddressByteSize())
    weak = "Weak" in value.GetTypeName()
    return "gone or unknown" if serial else "not loaded" if handle and not weak else "nullptr"


class Pointer:
    """Shows what is in the object."""

    def __init__(self, value, _):
        self.value = value

    def update(self):
        self.object = pointed(self.value)
        return False

    def has_children(self):
        return self.object is not None

    def num_children(self):
        return self.object.GetNumChildren() if self.object else 0

    def get_child_index(self, name):
        return self.object.GetIndexOfChildWithName(name) if self.object else -1

    def get_child_at_index(self, index):
        return self.object.GetChildAtIndex(index) if self.object else None


def shared_pointer(value, _):
    found = member(value, "Object")
    return (found.GetSummary() or found.GetValue()) if found.GetValueAsUnsigned(0) else "nullptr"


# Containers


def size(value, _):
    return f"size={value.GetNumChildren()}"


class Items:
    """Things in a row: `places` finds where each is."""

    def __init__(self, value, _):
        self.value = value
        self.kind, self.found = None, []

    def update(self):
        self.kind, self.found = None, []
        self.places()
        return False

    def has_children(self):
        return True

    def num_children(self):
        return len(self.found) if self.kind else 0

    def get_child_index(self, name):
        digits = name.strip("[]")
        return int(digits) if digits.isdigit() else -1

    def get_child_at_index(self, index):
        if not 0 <= index < self.num_children():
            return None
        return self.value.CreateValueFromAddress(f"[{index}]", self.found[index], self.kind)


def start_of(allocator):
    """Where an array's things are: beside it if they are few, or elsewhere."""
    elsewhere = number(allocator, "SecondaryData", "Data")
    inside = member(allocator, "InlineData")
    if inside.IsValid():
        return elsewhere or inside.GetLoadAddress()
    return number(allocator, "Data")


class Array(Items):
    def places(self):
        self.kind = argument(self.value, 0)
        count = member(self.value, "ArrayNum").GetValueAsSigned(0)
        start = start_of(member(self.value, "AllocatorInstance"))
        if self.kind and start and 0 < count < 1 << 28:
            self.found = range(start, start + count * self.kind.GetByteSize(), self.kind.GetByteSize())


class Set(Items):
    """Also what a map has inside. Some places in it are free."""

    def places(self):
        inside = self.pairs()
        compact = member(inside, "NumElements")
        self.kind = self.item()
        if not self.kind:
            return
        width = self.kind.GetByteSize()
        if compact.IsValid():
            start = number(inside, "Elements", "Data") or start_of(member(inside, "Elements"))
            self.found = range(start, start + compact.GetValueAsUnsigned(0) * width, width) if start else []
            return
        elements = member(inside, "Elements")
        count = member(elements, "Data", "ArrayNum").GetValueAsSigned(0)
        start = start_of(member(elements, "Data", "AllocatorInstance"))
        used = start_of(member(elements, "AllocationFlags", "AllocatorInstance"))
        if not start or not 0 < count < 1 << 24:
            return
        # After each come two numbers of the hash.
        align = max(4, self.kind.GetByteAlign() if hasattr(self.kind, "GetByteAlign") else 4)
        step = (width + 3) // 4 * 4 + 8
        step = (step + align - 1) // align * align
        bits = read(self.value, used, (count + 31) // 32 * 4)
        taken = (at for at in range(count) if at // 8 < len(bits) and bits[at // 8] >> at % 8 & 1)
        self.found = [start + at * step for at in taken]

    def pairs(self):
        return self.value

    def item(self):
        return argument(self.value, 0)


class Map(Set):
    def pairs(self):
        return member(self.value, "Pairs")

    def item(self):
        return argument(member(self.value, "Pairs"), 0)


def pair(value, _):
    key, held = value.GetChildMemberWithName("Key"), value.GetChildMemberWithName("Value")
    if not key.IsValid():
        return None
    return " = ".join(one.GetSummary() or one.GetValue() or "{…}" for one in (key, held))


# Numbers that belong together


def parts(*names):
    def show(value, _):
        found = [(name, member(value, name)) for name in names]
        return " ".join(f"{name}={one.GetValue()}" for name, one in found if one.IsValid()) or None

    return show


vector = parts("X", "Y", "Z", "W")
rotator = parts("Pitch", "Yaw", "Roll")
color = parts("R", "G", "B", "A")


def __lldb_init_module(debugger, _):
    here = __name__

    def do(what):
        debugger.HandleCommand(f"type {what} -w Unreal")

    def summary(function, pattern, more=""):
        do(f'summary add -e {more} -F {here}.{function} -x "{pattern}"')

    def inside(name, pattern):
        do(f'synthetic add -l {here}.{name} -x "{pattern}"')

    summary("string", "^F(Ansi|Utf8)?String$")
    summary("name", "^F(Minimal|Script)?Name$")
    do(f"summary add -e -F {here}.object_name --recognizer-function {here}.is_object")
    for kind in ("TObjectPtr", "TWeakObjectPtr", "TAutoWeakObjectPtr"):
        summary("pointer", f"^{kind}<.+>$")
        inside("Pointer", f"^{kind}<.+>$")
    summary("shared_pointer", "^TShared(Ptr|Ref)<.+>$")
    for kind, name in (("TArray", "Array"), ("TSet", "Set"), ("TMap", "Map"), ("TMultiMap", "Map")):
        summary("size", f"^{kind}<.+>$")
        inside(name, f"^{kind}<.+>$")
    summary("pair", "^TTuple<.+>$")
    summary("vector", "^UE::Math::T(IntVector[234]|IntPoint|Vector[24]?|Quat)<.+>$")
    summary("rotator", "^UE::Math::TRotator<.+>$")
    summary("color", "^F(Linear)?Color$")
    debugger.HandleCommand("type category enable Unreal")
