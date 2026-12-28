instance-default-name = Instance 1

nav-back = Back
nav-home = Home
nav-recents = Recent apps

title-help = Help
title-menu = Menu
title-minimize = Minimize
title-maximize = Maximize
title-restore = Restore
title-close = Close
close-confirm-title = Quit NekoPlayer?
close-confirm-text = Android will be shut down.
close-confirm-quit = Quit
close-confirm-cancel = Cancel
sidebar-collapse = Collapse sidebar
sidebar-expand = Expand sidebar

tool-fullscreen = Fullscreen
tool-volume = Volume
audio-title = Audio
audio-stream-media = Media & games
audio-stream-ring = Ringtone & system sounds
audio-stream-notification = Notifications
audio-stream-other = Other
audio-mute = Mute
audio-unmute = On
audio-mute-all = Mute all
audio-unmute-all = Unmute all
audio-unavailable = Android reported no volumes.
audio-hint = In Android, system sounds such as taps belong to the ringtone.
audio-master-hint = Mute all is on: the emulator plays no sound at all.
tool-keymapping = Key mapping
tool-screenshot = Screenshot
tool-install-apk = Install APK
tool-files = Files
tool-clipboard = Clipboard
clipboard-paste = Paste text from Windows into Android
clipboard-copy = Take text copied in Android to Windows
tool-rotate = Rotate
tool-shake = Shake
tool-location = Location (GPS)
tool-settings = Settings

screen-placeholder-title = Android screen
screen-placeholder-hint = Engine not connected – this is the UI prototype.
toast-no-engine = { $action }: Android is not running yet.

settings-title = Settings
settings-cat-performance = Performance
settings-cat-display = Display
settings-cat-graphics = Graphics
settings-cat-device = Phone (device profile)
settings-cat-shortcuts = Shortcuts
settings-cat-preferences = Preferences
settings-cat-advanced = Advanced
settings-cat-about = About
settings-coming-soon = Coming in a later version.
settings-close = Close

pref-language = Language
pref-language-system = System language

shortcuts-hint = Your own shortcuts will be set here.
shortcuts-unbound = Not set

advanced-adb = ADB access (127.0.0.1 only)
advanced-adb-hint = For modding tools. Address: 127.0.0.1:{ $port }

about-version = Version { $version }
about-root = Portable folder
about-license = License: PolyForm Noncommercial 1.0.0 – free for any noncommercial use, selling is not allowed.

location-title = Set location
location-latitude = Latitude
location-longitude = Longitude
location-apply = Apply
location-offline-hint = Sent to Android as a regular GPS signal. Map search (OpenStreetMap) is optional and off by default.
location-set = Location saved: { $lat }, { $lon } (sent as soon as Android is running)

error-root-not-writable = The NekoPlayer folder is not writable: { $error }. Move NekoPlayer to a folder outside "Program Files".

pref-instance-name = Instance name
pref-instance-name-hint = Shown in the title bar and the taskbar.
about-support = NekoPlayer is free. If you like it, you can support it voluntarily on Ko-fi:
update-check = Check for updates
update-hint = Asks GitHub for a new version, only when you click.
update-checking = Checking for updates…
update-up-to-date = NekoPlayer is up to date.
update-available = Version { $version } is out ({ $size })
update-install = Download and install
update-restart-hint = Android is shut down for it, then NekoPlayer starts again. Your games and settings stay.
update-close-others = Close the other instances first to install.
update-cancelled = Cancelled. The download picks up where it stopped next time.
update-restarting = Installed. NekoPlayer starts again…
update-failed = Update failed: { $error }
update-done = NekoPlayer was updated to version { $version }.
update-install-failed = The update could not be installed: { $error }

menu-settings = Settings
menu-pin = Always on top
menu-lock-size = Lock window size

boot-title = Kitty is rotating...
boot-hint = Android is starting … { $seconds } s
engine-not-installed-title = Android engine missing
engine-not-installed = { $detail }.
engine-failed-title = Android could not start
engine-failed = { $detail }
engine-stopped = Android has stopped.
toast-coming-soon = { $action }: coming in a later version.
toast-action-failed = { $action } failed: { $error }
toast-screenshot-saved = Screenshot saved in { $path }
location-sent = Location set: { $lat }, { $lon }toast-files-done = Done: { $files }
toast-copied-to-windows = Copied to the Windows clipboard

settings-default = Default
settings-next-start = Applies from the next start.
perf-cores = CPU cores
perf-cores-hint = Your PC has { $threads } threads.
perf-ram = Memory
perf-ram-hint = Android 17 needs about 4 GB.
perf-arm = ARM translation
perf-arm-google = Google (part of Google's Android image)
perf-arm-nyanslator = NekoPlayer Nyanslator (own translator)
gfx-renderer = Graphics renderer
gfx-opengl-hint = Straight through the graphics driver.
gfx-directx-hint = Through Direct3D 12 (Mesa).
gfx-vulkan-hint = Through ANGLE.
tool-performance = Performance overlay
perf-overlay-fps = FPS
perf-overlay-cpu = CPU (Android)
perf-overlay-ram = RAM (Android)
display-resolution = Resolution
display-dpi = Pixel density (DPI)
display-dpi-hint = Higher = larger text.
display-refresh = Refresh rate
display-refresh-hint = Maximum frames per second.
settings-not-available = not available yet
perf-priority = Priority
perf-priority-balanced = Balanced
perf-priority-game = High performance
pref-discord = Discord
pref-discord-show = Show status in Discord
pref-discord-hint = Shows NekoPlayer, the game in front and the time played.
pref-home = Home screen
pref-home-google = Google (Pixel Launcher)
pref-home-hint = NekoLauncher is NekoPlayer's own home screen. Applies from the next start.
discord-home = Home screen
discord-booting = Android is starting
settings-wip = Work in progress

# BlueStacks import
menu-import-bluestacks = Import from BlueStacks
menu-instances = Instances
instance-numbered = Instance { $n }
instances-title = Instances
instances-memory = Memory: { $used } of { $total } for running instances
instances-running = running
instances-stopped = off
instances-details = { $cores } cores · { $ram } RAM · { $size } used · { $state }
instances-open = Start
instances-show = Show
instances-clone = Clone
instances-clone-stop-first = Close the instance first to clone it.
instances-delete = Delete
instances-delete-confirm = Really delete?
instances-cloning = Cloning { $from }…
instances-new = New instance
instances-name-hint = Name
instances-light = Light (2 cores, 2 GB)
instances-create = Create
instances-hint = Each instance is its own Android in its own window. A new one sets itself up on its first start; a clone takes over all apps and data.
import-title = Import from BlueStacks
import-no-android = Android is still starting. Try again in a moment.
import-searching = Looking for BlueStacks …
import-not-installed = BlueStacks was not found.
import-adb-off = Turn on ADB in BlueStacks: Settings → Advanced → Android Debug Bridge.
import-not-running = Start BlueStacks and try again.
import-retry = Try again
import-instance = BlueStacks: { $name }
import-no-apps = No apps found.
import-hint = Copies the app, OBB and Android/data. Game progress comes back through your in-game account.
import-start = Import
import-keep-open = Keeps running if you close this window.
import-cancel = Cancel
import-done = Done: { $count } imported.
import-close = Close

# First-start setup
setup-title = Setup
setup-engine-missing = NekoPlayer's files are missing (crosvm). Unpack NekoPlayer's download again.
setup-loading = Reading Google's catalog…
setup-intro = Android comes straight from Google. NekoPlayer downloads once:
setup-part-tools = Platform tools { $revision }
setup-part-android = Android { $version } with Google Play (r{ $revision })
setup-total = Download: { $size }
setup-license = Google's license
setup-accept = I have read Google's license and agree to it.
setup-intro-directx = For DirectX NekoPlayer needs Microsoft's DXIL validator. It comes straight from Microsoft:
setup-part-directx = DXIL validator from Microsoft's DirectX Shader Compiler { $revision }
setup-license-microsoft = Microsoft's license
setup-licenses = Licenses from Google and Microsoft
setup-accept-microsoft = I have read Microsoft's license and agree to it.
setup-accept-all = I have read the licenses and agree to them.
setup-start = Download
setup-step = Part { $index } of { $count }
setup-downloading = Downloading
setup-checking = Checking
setup-unpacking = Unpacking
setup-resume-hint = You can cancel any time; the download picks up where it stopped.
setup-cancel = Cancel
setup-cancelled = Cancelled. The download picks up where it stopped next time.
setup-retry = Try again
setup-failed = Error: { $error }
