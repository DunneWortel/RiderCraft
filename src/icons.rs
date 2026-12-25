//! The coloured icons: IntelliJ IDEA Community Edition's, and our own for the rest.

use gpui_kit::prelude::*;
use gpui_kit::*;

/// An icon in its own colours, as wide and high as `size`.
#[derive(Clone, Copy, PartialEq)]
pub struct Glyph {
    path: &'static str,
    /// The same, for the light theme.
    light: &'static str,
    size: f32,
    drawing: &'static str,
}

macro_rules! glyphs {
    ($($name:ident = $size:literal $path:literal),* $(,)?) => {
        $(pub const $name: Glyph = Glyph {
            path: concat!("ridercraft/", $path, ".svg"),
            light: concat!("ridercraft/light/", $path, ".svg"),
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
    BOOKMARK = 16. "own/bookmark",
    BOOKMARKS_WINDOW = 20. "own/bookmarks",
    VERSIONS_WINDOW = 20. "expui/general/history",
    RUN_CONFIG = 16. "own/runConfig",
    RUN_CONFIG_LIVE = 16. "own/runConfigLive",
    COMPOUND = 16. "own/compound",
    BUILD_STEP = 16. "expui/toolwindows/build@20x20",
    SOLUTION_WINDOW = 20. "expui/toolwindows/project@20x20",
    STRUCTURE = 20. "expui/toolwindows/structure@20x20",
    DEBUG_WINDOW = 20. "expui/toolwindows/debug@20x20",
    RUN_WINDOW = 20. "expui/toolwindows/run@20x20",
    TERMINAL_WINDOW = 20. "expui/toolwindows/terminal@20x20",
    PROBLEMS_WINDOW = 20. "expui/toolwindows/problems@20x20",
    FIND_WINDOW = 20. "expui/toolwindows/find@20x20",
    TESTS_WINDOW = 20. "own/tests",
    PACKAGES_WINDOW = 20. "own/packages",
    COVERAGE_WINDOW = 20. "expui/toolwindows/coverage@20x20",
    PLUGINS_WINDOW = 20. "own/plugins",
    HTTP_WINDOW = 20. "own/http",
    DATABASE_WINDOW = 20. "own/databaseWindow",
    DATABASE = 16. "own/database",
    DOCKER_WINDOW = 20. "own/dockerWindow",
    UNREAL_WINDOW = 20. "own/unrealWindow",
    DOCKER = 16. "own/docker",
    KEY = 16. "own/key",
    INDEX = 16. "own/index",
    VIEW = 16. "own/view",
    PROFILER_WINDOW = 20. "expui/toolwindows/profiler@20x20",
    COVER = 16. "expui/run/runWithCoverage",
    PROFILE = 16. "expui/run/profile",
    MINIMIZE = 10. "own/minimize",
    MAXIMIZE = 10. "own/maximize",
    UNMAXIMIZE = 10. "own/unmaximize",
    CLOSE_WINDOW = 10. "own/close",
    COMMIT_WINDOW = 20. "expui/toolwindows/commit@20x20",
    GIT_WINDOW = 20. "expui/toolwindows/vcs@20x20",
    NOTICES_WINDOW = 20. "expui/toolwindows/notifications@20x20",
    SETTINGS = 20. "expui/general/settings@20x20",
    SETTING = 16. "expui/general/settings",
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
    STASH = 16. "own/stash",
    UNSTASH = 16. "own/unstash",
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
    BULB = 16. "own/bulb",
    RERUN = 16. "expui/run/rerun",
    ERROR = 16. "expui/status/error",
    WARNING = 16. "own/warning",
    SUGGESTION = 16. "own/suggestion",
    // Beside questions.
    QUESTION = 24. "own/question",
    CAUTION = 24. "own/caution",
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
    TEST_NOT_RUN = 16. "own/testNotRun",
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
    UNREAL = 16. "own/unreal",
    DEPENDENCIES = 16. "own/dependencies",
    LIBRARY = 16. "expui/nodes/library",
    LIBRARIES = 16. "expui/nodes/libraryFolder",
    FOLDER = 16. "expui/nodes/folder",
    CSHARP = 16. "expui/fileTypes/Csharp",
    CPP = 16. "own/cpp",
    HEADER = 16. "own/header",
    JSON = 16. "expui/fileTypes/json",
    XML = 16. "expui/fileTypes/xml",
    TEXT = 16. "expui/fileTypes/text",
    MARKDOWN = 16. "expui/fileTypes/markdown",
    CONFIG = 16. "expui/fileTypes/config",
    HTML = 16. "expui/fileTypes/html",
    YAML = 16. "expui/fileTypes/yaml",
    IMAGE = 16. "expui/fileTypes/image",
    REQUESTS = 16. "own/requests",
    UNKNOWN = 16. "expui/fileTypes/unknown",
    CLASS = 16. "expui/nodes/class",
    METHOD = 16. "own/method",
    NAMESPACE = 16. "own/namespace",
    PROPERTY = 16. "expui/nodes/property",
    STRUCT = 16. "own/struct",
    INTERFACE = 16. "own/interface",
    ENUM = 16. "own/enum",
    ENUM_MEMBER = 16. "own/enumMember",
    DELEGATE = 16. "own/delegate",
    FIELD = 16. "own/field",
    CONSTANT = 16. "own/constant",
    EVENT = 16. "own/event",
    KEYWORD = 16. "own/keyword",
    SNIPPET = 16. "own/snippet",
    LOCAL = 16. "own/local",
    PARAMETER = 16. "own/parameter",
    TYPE_PARAMETER = 16. "own/typeParameter",
    VALUE = 16. "own/value",
}

impl Glyph {
    /// In one colour, for buttons that are filled.
    pub fn tinted(self, color: impl Into<Hsla>) -> Svg {
        svg().path(self.path()).size(px(self.size)).flex_none().text_color(color)
    }

    /// In another size than it was drawn for.
    pub fn sized(self, size: f32) -> Self {
        Self { size, ..self }
    }

    pub fn path(self) -> &'static str {
        if crate::look::is_light() { self.light } else { self.path }
    }
}

impl std::fmt::Debug for Glyph {
    fn fmt(&self, to: &mut std::fmt::Formatter) -> std::fmt::Result {
        to.write_str(self.path)
    }
}

impl IntoElement for Glyph {
    type Element = Img;

    fn into_element(self) -> Img {
        img(self.path()).size(px(self.size)).flex_none()
    }
}

/// What the light theme's icons have for the colours of the dark ones.
const LIGHT: [(&str, &str); 27] = [
    ("#CED0D6", "#6C707E"),
    ("#B4B8BF", "#818594"),
    ("#9DA0A8", "#818594"),
    ("#6F737A", "#A8ADBD"),
    ("#6f757b", "#A8ADBD"),
    ("#43454A", "#EBECF0"),
    ("#191A1C", "#FFFFFF"),
    ("#548AF7", "#3574F0"),
    ("#25324D", "#EDF3FF"),
    ("#57965C", "#208A3C"),
    ("#4E9D6C", "#208A3C"),
    ("#5FAD65", "#208A3C"),
    ("#253627", "#F2FCF3"),
    ("#DB5C5C", "#DB3B4B"),
    ("#402929", "#FFF7F7"),
    ("#5E3838", "#FFF7F7"),
    ("#B589EC", "#834DF0"),
    ("#A571E6", "#834DF0"),
    ("#B568D9", "#834DF0"),
    ("#2F2936", "#FAF5FF"),
    ("#C77D55", "#E66D17"),
    ("#F2C55C", "#FFAF0F"),
    ("#D9B72B", "#FFAF0F"),
    ("#CFA13F", "#FFAF0F"),
    ("#5E4D33", "white"),
    ("#30453C", "#F2FCF3"),
    // The buttons of the window.
    ("#fff", "#000"),
];

/// The drawing of an icon. The files have the grey of the usual dark theme, Rider's own is darker.
pub fn load(path: &str) -> Option<String> {
    let glyph = ALL.iter().find(|glyph| glyph.path == path || glyph.light == path)?;
    if path == glyph.light {
        let light = LIGHT.iter().fold(glyph.drawing.to_string(), |drawing, (dark, light)| drawing.replace(dark, light));
        return Some(light);
    }
    Some(glyph.drawing.replace("#CED0D6", "#C3C5CB"))
}

/// What stands for a file, by its name.
pub fn file(path: &std::path::Path) -> Glyph {
    // `.gitignore` is all name to the system.
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let extension = name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default();
    if crate::docker::is_dockerfile(path) {
        return DOCKER;
    }
    match extension {
        "cs" | "csx" => CSHARP,
        "json" | "uplugin" => JSON,
        "uproject" => UNREAL,
        "cpp" | "cc" | "cxx" | "c" | "inl" | "ipp" | "usf" | "ush" => CPP,
        "h" | "hh" | "hpp" | "hxx" => HEADER,
        "xml" | "xaml" | "axaml" | "csproj" | "props" | "targets" | "pubxml" | "resx" => XML,
        "sln" | "slnx" => SOLUTION,
        "txt" | "log" => TEXT,
        "md" => MARKDOWN,
        "config" | "editorconfig" | "gitignore" | "ini" | "toml" => CONFIG,
        "html" | "cshtml" | "razor" => HTML,
        "yml" | "yaml" => YAML,
        "http" | "rest" => REQUESTS,
        "sql" => DATABASE,
        "png" | "jpg" | "jpeg" | "gif" | "ico" | "svg" | "bmp" | "webp" => IMAGE,
        _ => UNKNOWN,
    }
}
