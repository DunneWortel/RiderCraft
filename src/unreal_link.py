"""Runs in the Unreal editor that RiderCraft started, and does there what
RiderCraft asks: play, pause, stop, Live Coding, and opening Blueprints. The other way
round, the menus of assets and actors get an item that shows their C++ class.

The editor's own Python plugin runs it, so neither the project nor the engine
is changed. The editor connects to RiderCraft and listens to nobody else.
Each message is a line of JSON."""

import json
import os
import socket

import unreal

PORT = "RIDERCRAFT_LINK"


def world():
    return unreal.get_editor_subsystem(unreal.UnrealEditorSubsystem).get_game_world()


def level():
    return unreal.get_editor_subsystem(unreal.LevelEditorSubsystem)


def is_paused():
    game = world()
    return bool(game and unreal.GameplayStatics.is_game_paused(game))


def console(command):
    unreal.SystemLibrary.execute_console_command(None, command)


def play(ask):
    settings = unreal.load_object(None, "/Script/UnrealEd.Default__LevelEditorPlaySettings")
    if "PlayNumberOfClients" in ask:
        settings.set_editor_property("PlayNumberOfClients", ask["PlayNumberOfClients"])
    if "PlayNetMode" in ask:
        # Python has no name for the kind of this setting, so it goes by number.
        library = unreal.SystemLibrary.get_default_object()
        number = ("PIE_Standalone", "PIE_ListenServer", "PIE_Client").index(ask["PlayNetMode"])
        library.call_method("SetBytePropertyByName", (settings, "PlayNetMode", number))
    level().editor_request_begin_play()


def pause(ask):
    game = world()
    if not game or not unreal.GameplayStatics.set_game_paused(game, ask["on"]):
        raise RuntimeError("the game can't be paused now")


def compile_live(_):
    console("LiveCoding.Compile")


def class_name(path):
    """`/Script/CoreUObject.Class'/Script/Engine.Actor'` is Actor."""
    return str(path or "").rstrip("'").rsplit("/", 1)[-1].rsplit(".", 1)[-1]


def blueprints(_):
    registry = unreal.AssetRegistryHelpers.get_asset_registry()
    kinds = [unreal.TopLevelAssetPath("/Script/Engine", "Blueprint")]
    wanted = unreal.ARFilter(class_paths=kinds, package_paths=["/Game"], recursive_classes=True, recursive_paths=True)
    return [
        {
            "path": str(asset.package_name),
            "parent": class_name(asset.get_tag_value("ParentClass")),
            "native": class_name(asset.get_tag_value("NativeParentClass")),
        }
        for asset in registry.get_assets(wanted) or []
    ]


def open_asset(ask):
    asset = unreal.load_asset(ask["path"])
    if not asset:
        raise RuntimeError("there is no " + ask["path"])
    unreal.get_editor_subsystem(unreal.AssetEditorSubsystem).open_editor_for_assets([asset])


def chosen_class():
    """The C++ class of what is chosen in the Content Browser or the level."""
    for asset in unreal.EditorUtilityLibrary.get_selected_asset_data():
        # A C++ class itself, or a Blueprint, which names the one it is of.
        path = str(asset.package_name)
        if path.startswith("/Script/"):
            return str(asset.asset_name)
        return class_name(asset.get_tag_value("NativeParentClass"))


def chosen_actor_class():
    for actor in unreal.get_editor_subsystem(unreal.EditorActorSubsystem).get_selected_level_actors():
        path = actor.get_class().get_path_name()
        return class_name(path) if path.startswith("/Script/") else type(actor).__name__


def add_menus():
    # The code of a menu item is text, which finds this through the module.
    unreal.ridercraft = lambda chosen: link.say({"show": chosen()}) if chosen() else None
    unreal.ridercraft_asset, unreal.ridercraft_actor = chosen_class, chosen_actor_class
    menus = unreal.ToolMenus.get()
    for name, chosen in (("ContentBrowser.AssetContextMenu", "asset"), ("LevelEditor.ActorContextMenu", "actor")):
        item = unreal.ToolMenuEntry(name="ShowInRiderCraft", type=unreal.MultiBlockType.MENU_ENTRY)
        item.set_label("Show C++ Class in RiderCraft")
        code = f"import unreal; unreal.ridercraft(unreal.ridercraft_{chosen})"
        item.set_string_command(unreal.ToolMenuStringCommandType.PYTHON, "", code)
        menu = menus.extend_menu(name)
        menu.add_section("RiderCraft", "RiderCraft")
        menu.add_menu_entry("RiderCraft", item)
    menus.refresh_all_widgets()


DOES = {
    "play": play,
    "pause": pause,
    "stop": lambda _: level().editor_request_end_play(),
    "compile": compile_live,
    "blueprints": blueprints,
    "open": open_asset,
}


class Link:
    def __init__(self, port):
        self.socket = socket.create_connection(("127.0.0.1", port), 5)
        self.socket.setblocking(False)
        self.came, self.goes, self.state = b"", b"", None
        self.ticks = unreal.register_slate_post_tick_callback(self.tick)

    def say(self, message):
        self.goes += json.dumps(message).encode() + b"\n"

    def tick(self, _):
        try:
            state = {"playing": level().is_in_play_in_editor(), "paused": is_paused()}
            if state != self.state:
                self.state = state
                self.say(state)
            self.listen()
            if self.goes:
                self.goes = self.goes[self.socket.send(self.goes):]
        except BlockingIOError:
            pass
        except OSError:
            # RiderCraft is gone.
            unreal.unregister_slate_post_tick_callback(self.ticks)
            self.socket.close()

    def listen(self):
        try:
            data = self.socket.recv(65536)
            if not data:
                raise ConnectionResetError
            self.came += data
        except BlockingIOError:
            pass
        while b"\n" in self.came:
            line, self.came = self.came.split(b"\n", 1)
            ask = json.loads(line)
            try:
                self.say({"id": ask["id"], "answer": DOES[ask["do"]](ask)})
            except Exception as error:
                self.say({"id": ask["id"], "error": str(error)})


if os.environ.get(PORT):
    try:
        link = Link(int(os.environ[PORT]))
        add_menus()
    except OSError as error:
        unreal.log_warning("RiderCraft does not answer: " + str(error))
