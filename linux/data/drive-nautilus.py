"""The commands of Drive in the context menu of GNOME Files, and marks for files that are not on this computer."""

import os
import subprocess

from gi.repository import GObject, Nautilus

DRIVECTL = "@BIN@/drivectl"


def status(file):
    """online, local or kept. None for files outside of Drive."""
    location = file.get_location()
    path = location.get_path() if location else None
    try:
        return path and os.getxattr(path, "user.drive.status").decode()
    except OSError:
        return None


class DriveExtension(GObject.GObject, Nautilus.MenuProvider, Nautilus.InfoProvider):
    # Version 3 of the interface also passes the window.
    def get_file_items(self, *arguments):
        files = arguments[-1]
        states = {status(file) for file in files}
        if not files or None in states:
            return []
        items = []
        if states != {"kept"}:
            items.append(self.item("keep", "Always Keep Offline", files))
        if "kept" in states:
            items.append(self.item("unkeep", "Allow Automatic Removal", files))
        if "kept" not in states and ("local" in states or any(file.is_directory() for file in files)):
            items.append(self.item("free", "Remove Download", files))
        return items

    def get_background_items(self, *arguments):
        return []

    def item(self, command, label, files):
        item = Nautilus.MenuItem(name="Drive::" + command, label=label)
        paths = [file.get_location().get_path() for file in files]
        item.connect("activate", lambda _: subprocess.Popen([DRIVECTL, command, *paths], start_new_session=True))
        return item

    def update_file_info(self, file):
        state = status(file)
        if state == "online" and not file.is_directory():
            file.add_emblem("drive-cloud-symbolic")
        elif state == "kept":
            file.add_emblem("emblem-default-symbolic")
