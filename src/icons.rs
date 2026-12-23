//! The coloured icons: IntelliJ IDEA Community Edition's, and our own for the rest.

use gpui_kit::prelude::*;
use gpui_kit::*;

/// An icon in its own colours, as wide and high as `size`.
#[derive(Clone, Copy, PartialEq)]
pub struct Glyph {
    path: &'static str,
    size: f32,
    drawing: &'static str,
}

macro_rules! glyphs {
    ($($name:ident = $size:literal $path:literal),* $(,)?) => {
        $(pub const $name: Glyph = Glyph {
            path: concat!("ridercraft/", $path, ".svg"),
            size: $size,
            drawing: include_str!(concat!("../assets/icons/", $path, ".svg")),
        };)*
        const ALL: &[Glyph] = &[$($name),*];
    };
}

glyphs! {
    // The title bar and the strip.
    MENU = 20. "expui/general/windowsMenu@20x20",
    BACK = 20. "own/back",
    FORWARD = 20. "own/forward",
    SEARCH_LARGE = 20. "expui/general/search@20x20",
    SEARCH = 16. "expui/general/search",
    MORE = 16. "expui/general/moreVertical",
    MORE_WIDE = 20. "own/more",
    BUILD = 20. "expui/toolwindows/build@20x20",
    RUN_CONFIG = 16. "own/runConfig",
    RUN_CONFIG_LIVE = 16. "own/runConfigLive",
    SOLUTION_WINDOW = 20. "expui/toolwindows/project@20x20",
    STRUCTURE = 20. "expui/toolwindows/structure@20x20",
    DEBUG_WINDOW = 20. "expui/toolwindows/debug@20x20",
    RUN_WINDOW = 20. "expui/toolwindows/run@20x20",
    TERMINAL_WINDOW = 20. "expui/toolwindows/terminal@20x20",
    PROBLEMS_WINDOW = 20. "expui/toolwindows/problems@20x20",
    FIND_WINDOW = 20. "expui/toolwindows/find@20x20",
    TESTS_WINDOW = 20. "own/tests",
    PACKAGES_WINDOW = 20. "own/packages",
    MINIMIZE = 10. "own/minimize",
    MAXIMIZE = 10. "own/maximize",
    UNMAXIMIZE = 10. "own/unmaximize",
    CLOSE_WINDOW = 10. "own/close",
    COMMIT_WINDOW = 20. "expui/toolwindows/commit@20x20",
    GIT_WINDOW = 20. "expui/toolwindows/vcs@20x20",
    NOTICES_WINDOW = 20. "expui/toolwindows/notifications@20x20",
    SETTINGS = 20. "expui/general/settings@20x20",
    // Version control.
    OUTGOING = 10. "own/outgoing",
    INCOMING = 10. "own/incoming",
    EDIT = 16. "expui/general/edit",
    COPY = 16. "own/copy",
    BRANCH = 16. "expui/general/vcs",
    TAG = 16. "expui/nodes/tag",
    // In version control: a tag, and the branch that is checked out.
    LABEL = 16. "own/tag",
    CURRENT = 16. "own/current",
    FETCH = 16. "expui/vcs/fetch",
    UPDATE = 16. "expui/vcs/update",
    PUSH = 16. "expui/vcs/push",
    MERGE = 16. "expui/vcs/merge",
    REVERT = 16. "expui/vcs/revert",
    ABORT = 16. "expui/vcs/abort",
    DIFF = 16. "expui/vcs/diff",
    COMMIT = 16. "expui/vcs/changes",
    REFRESH = 16. "expui/general/refresh",
    ADD = 16. "expui/general/add",
    HISTORY = 16. "expui/general/history",
    UP = 16. "expui/general/up",
    DOWN = 16. "expui/general/down",
    SPLIT = 16. "expui/general/splitVertically",
    UNFOLD = 16. "expui/general/expandAll",
    FOLD = 16. "expui/general/collapseAll",
    AS_TREE = 16. "expui/general/showAsTree",
    // Everywhere.
    INFO = 16. "expui/status/info",
    SUCCESS = 16. "expui/status/success",
    DELETE = 16. "expui/general/delete",
    CHEVRON_DOWN = 16. "expui/general/chevronDown",
    CHEVRON_RIGHT = 16. "expui/general/chevronRight",
    CHEVRON_UP = 16. "expui/general/chevronUp",
    CLOSE = 16. "expui/general/closeSmall",
    LEFT = 16. "expui/general/left",
    LOCATE = 16. "expui/general/locate",
    WATCHED = 16. "expui/general/show",
    ZOOM_IN = 16. "expui/image/zoomIn",
    ZOOM_OUT = 16. "expui/image/zoomOut",
    FIT = 16. "expui/image/fitContent",
    TABLE = 16. "expui/nodes/dataTables",
    GRAPH = 16. "expui/graph/graphLayout",
    HIDE = 16. "own/hide",
    LOCKED = 16. "expui/general/locked",
    UNLOCKED = 16. "expui/general/unlocked",
    INDENT = 16. "expui/general/indentDetected",
    READY = 16. "own/ready",
    // Running and debugging.
    RUN = 16. "own/run",
    RERUN = 16. "expui/run/rerun",
    ERROR = 16. "expui/status/error",
    WARNING = 16. "own/warning",
    NO_PROBLEMS = 16. "expui/general/inspections/inspectionsOK",
    USAGES = 16. "own/usages",
    TYPE = 16. "own/type",
    DEBUG = 16. "expui/run/debugOutline",
    RESTART_DEBUG = 16. "expui/run/restartDebug",
    RESTART_DEBUG_FILLED = 16. "expui/run/restartDebugFilled",
    STOP = 16. "expui/run/stop",
    STOP_FILLED = 16. "own/halt",
    RESUME = 16. "expui/run/resume",
    RESUME_OUTLINED = 16. "expui/run/resumeOutlined",
    PAUSE = 16. "expui/run/pause",
    STEP_OVER = 16. "expui/run/stepOver",
    STEP_INTO = 16. "expui/run/stepInto",
    STEP_OUT = 16. "expui/run/stepOut",
    TEST_PASSED = 16. "expui/run/testPassed",
    TEST_FAILED = 16. "expui/run/testFailed",
    TEST_IGNORED = 16. "expui/run/testIgnored",
    THREADS = 16. "expui/toolwindows/debug",
    CONSOLE = 16. "own/console",
    STACKS = 16. "own/stacks",
    MEMORY = 16. "own/memory",
    BYTES = 16. "own/bytes",
    MODULES = 16. "own/modules",
    TASKS = 16. "own/tasks",
    WAITING = 16. "own/waiting",
    SCHEDULED = 16. "own/scheduled",
    STATEMENT = 16. "own/statement",
    BREAKPOINTS = 16. "expui/run/viewBreakpoints",
    MUTE = 16. "expui/run/muteBreakpoints",
    FRAME = 16. "expui/debugger/frame",
    // Files and what is in them.
    SOLUTION = 16. "own/solution",
    PROJECT = 16. "own/project",
    DEPENDENCIES = 16. "own/dependencies",
    LIBRARY = 16. "expui/nodes/library",
    LIBRARIES = 16. "expui/nodes/libraryFolder",
    FOLDER = 16. "expui/nodes/folder",
    CSHARP = 16. "expui/fileTypes/Csharp",
    JSON = 16. "expui/fileTypes/json",
    XML = 16. "expui/fileTypes/xml",
    TEXT = 16. "expui/fileTypes/text",
    MARKDOWN = 16. "expui/fileTypes/markdown",
    CONFIG = 16. "expui/fileTypes/config",
    HTML = 16. "expui/fileTypes/html",
    YAML = 16. "expui/fileTypes/yaml",
    IMAGE = 16. "expui/fileTypes/image",
    UNKNOWN = 16. "expui/fileTypes/unknown",
    CLASS = 16. "expui/nodes/class",
    METHOD = 16. "own/method",
    PROPERTY = 16. "expui/nodes/property",
}

impl Glyph {
    /// In one colour, for buttons that are filled.
    pub fn tinted(self, color: impl Into<Hsla>) -> Svg {
        svg().path(self.path).size(px(self.size)).flex_none().text_color(color)
    }

    /// In another size than it was drawn for.
    pub fn sized(self, size: f32) -> Self {
        Self { size, ..self }
    }

    pub fn path(self) -> &'static str {
        self.path
    }
}

impl IntoElement for Glyph {
    type Element = Img;

    fn into_element(self) -> Img {
        img(self.path).size(px(self.size)).flex_none()
    }
}

/// The drawing of an icon. The files have the grey of the usual dark theme, Rider's own is darker.
pub fn load(path: &str) -> Option<String> {
    let glyph = ALL.iter().find(|glyph| glyph.path == path)?;
    Some(glyph.drawing.replace("#CED0D6", "#C3C5CB"))
}

/// What stands for a file, by its name.
pub fn file(path: &std::path::Path) -> Glyph {
    // `.gitignore` is all name to the system.
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let extension = name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default();
    match extension {
        "cs" | "csx" => CSHARP,
        "json" => JSON,
        "xml" | "xaml" | "axaml" | "csproj" | "props" | "targets" | "resx" => XML,
        "sln" | "slnx" => SOLUTION,
        "txt" | "log" => TEXT,
        "md" => MARKDOWN,
        "config" | "editorconfig" | "gitignore" | "ini" | "toml" => CONFIG,
        "html" | "cshtml" | "razor" => HTML,
        "yml" | "yaml" => YAML,
        "png" | "jpg" | "jpeg" | "gif" | "ico" | "svg" | "bmp" | "webp" => IMAGE,
        _ => UNKNOWN,
    }
}
