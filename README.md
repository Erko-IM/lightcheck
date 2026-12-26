## Lightcheck

The point of this is to have a photo viewer that opens whatever you throw at it, right away, and shows it in the colours it actually has: in true 10 bit if your screen does that, and in Adobe RGB, Display P3, sRGB or whatever space your screen is in, by its own calibration profile. It is meant as a replacement for Windows Photo Viewer, but works the same on macos, Windows 10 and 11, and Linux.

It also converts pictures from any format it opens to any format it writes, HEIC included, both ways, and needs no codecs from the Microsoft Store or anything else installed for it.

It is written in Rust and draws on the graphics card. Massive files, like 100 to 200 MB TIFFs, are what it was made for.

Easiest way to install it is from a terminal. On a Mac or Linux (x86_64):

```sh
curl -fsSL https://raw.githubusercontent.com/Erko-IM/lightcheck/main/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Erko-IM/lightcheck/main/install.ps1 | iex
```

Same command again updates it. It downloads the latest release and installs it: into /Applications on a Mac, into AppData\Local\lightcheck with a Start menu shortcut on Windows (Settings, Apps removes it), and into ~/.local/share/lightcheck on Linux, with an entry among your apps (deleting that folder, ~/.local/bin/lightcheck and ~/.local/share/applications/lightcheck.desktop removes it). Installed this way, macos and Windows don't complain about the app not being signed, because only what a browser or the like downloads gets marked as coming from the internet.

Which version you have is at the bottom of the settings, with a button that opens the releases page. lightcheck never looks for a newer one by itself.

The installers are also on the [releases page](https://github.com/Erko-IM/lightcheck/releases): a dmg for Macs, an exe for Windows, and a deb and an AppImage for Linux. It runs on macos 11, Windows 10 and Ubuntu 22.04, or anything newer or alike.

The first time you open the dmg file after downloading, macos says it cannot verify lightcheck, this is because the app is not signed with a paid Apple developer account. It most likely never will be. Click Done, then open System Settings, go to Privacy & Security, scroll down to the message about lightcheck and click Open Anyway. After that it opens like any other app.

From a terminal, this does the same if you don't want to bother with UI:

`xattr -dr com.apple.quarantine /Applications/lightcheck.app`

Windows complains the same way about a downloaded exe: when it says "Windows protected your PC", click More info, then Run anyway.

Other option is to clone the repo to your machine, and run "make install" from the repo root. It builds lightcheck, installs it, and installs all the necessary dependencies as well, except for a few things Windows and Linux need set up first, which the top of the Makefile lists. "make dmg", "make exe" and "make linux" build the installers themselves, and on a Mac "make packages" builds all four; a Mac builds the Windows and Linux ones in a Linux container, so Docker Desktop has to be running. "make ci" runs every check there is, for which it fetches 120 MB of raw files from [raw.pixls.us](https://raw.pixls.us) the first time, and "make hooks" has those for what a push changes run before it goes out. Check the Makefile to see what it is actually doing, in case you are worried.

This project is open-source - no catch, nothing proprietary. Use it, fork it, do whatever you want with it, but you cannot fork it to make it proprietary.

### Making it the app your pictures open with

On Windows and Linux, start lightcheck without a picture and click "Open pictures with lightcheck", which is in its settings too (the gear, or "s"). "Undo" there gives every format back to the app it had, and so does uninstalling on Windows. Files that other programs keep their work in, like PSD, XCF and SVG, stay with those. Windows lets only you change the formats that have an app picked for them already, mostly the common ones like JPEG and PNG: the settings name them, with a button to the page in Windows' own settings where you do that. On a Mac, right-click a picture in Finder, pick Get Info, then lightcheck under "Open with", and click Change All. On Linux your file manager has it under "Open with".

### Looking at pictures

Open a picture and the rest of its folder comes along: left and right go through it, and so do the wheel tilted, a two-finger swipe and the side buttons of a mouse. Drop files or a folder on the window to look at those (on Linux that only works under X11, Wayland doesn't pass them on yet). Pick several pictures and open them, and you get those in one window, without the rest of the folder. Explorer on Windows opens up to 100 at once.

On a Mac, macOS asks the first time you open a picture from Downloads, Desktop, Documents, a memory card or a network disk whether lightcheck may see that folder. It needs that to go on to the pictures next to yours. If you said no and changed your mind, turn it on in System Settings, Privacy & Security, Files & Folders. Folders macOS never asks about, like the inside of the Photos library, only open with Full Disk Access in the same place.

- The wheel zooms to where the pointer is, dragging moves the picture, and a double-click goes between the whole picture and 100%. "+" and "-" zoom too, "0" shows all of it, "1" is 100%.
- On a Mac's touchpad, pinching zooms, two fingers move a picture that is larger than the window, and a double tap with two fingers does what a double-click does. Two fingers move it under Wayland on Linux as well, and going up or down with them zooms there while all of the picture is in sight.
- On a touch screen, or with a pen, one finger moves a picture that is larger than the window, and a swipe goes on to the next one when it isn't. Two fingers zoom, a double tap does what a double-click does, a tap brings the buttons back, and a finger that rests opens the menu that a right-click does.
- Down and space go on to the next picture like right does, up and backspace go back like left, and Home and End go to the first and last picture of the folder.
- Hold an arrow key down to leaf through the folder. Each picture is shown before the next one comes, and is as sharp as it gets where you stop.
- On Windows the pictures come in the order the folder has in Explorer when you open one, whatever you sort or group it by. Where no window of Explorer shows the folder, and on a Mac and Linux, they come by name. In the settings you can have them always go by name or by date, oldest or newest first. The date is the one Explorer and Finder show as modified, which for a photo straight out of a camera is when it was taken.
- A thin pale yellow line runs around the picture, so that you see where a dark one ends. It's beside the picture and covers none of it.
- "f", Enter, F11 or the middle button is full screen. Esc goes back out of that, or out of whatever else is open, and with nothing open it closes lightcheck. In the settings you can have pictures open in full screen right away.
- "r" turns the picture, "shift+r" the other way. That goes for looking at it and for converting, the file itself stays as it is.
- "i" shows what the photo says about itself: camera, lens, exposure, place, and its colour space, or that it says none and which one lightcheck assumes, plus the size and date of the file and the values under the pointer.
- Page up and page down go through a file with several pictures in it.
- Delete moves the file to the bin right away, without asking. On a Mac that's command and delete, or fn and delete: the delete key alone goes to the previous picture, as backspace does elsewhere.
- Right-click (on a Mac also control and click) for copying the picture, opening it in another program, showing the file in its folder, the bin, and the settings. Ctrl+c copies too (on a Mac command and c), and "o" opens other files.
- Change a picture in another program and come back, and it shows what you saved there. New files in the folder turn up the same way.
- F1 or "?" lists all keys and gestures.
- "s" is the settings, "e" is converting, and ctrl+q or ctrl+w closes lightcheck (on a Mac with command instead of ctrl).

### Colours

Out of the box it uses the profile your system has for the screen the window is on, so if your screen is calibrated, there is nothing to set. Move the window to another screen and it changes over. In the settings you can pick sRGB, Display P3, DCI-P3, Adobe RGB, Rec. 2020 or any ICC profile for the screen instead, which is what you want if the screen is switched to its Adobe RGB mode but the system has no profile for it. On Windows that is for when HDR and "Automatically manage colour for apps" are both off: with either of them on, Windows matches every app's colours to the screen itself. A screen without a profile gets the colours it says it shows, which Windows passes on, so a wide one is used in full without setting anything. Only if you have switched such a screen to its sRGB mode do you have to pick sRGB in the settings, as it goes on saying what it could show.

10 bits need a word, because Windows gets in the way. Windows puts together what's in windows with 8 bits a colour, whatever the screen can do, unless HDR or "Automatically manage colour for apps" is on. There are two ways past that, and lightcheck takes the one your Windows has:

- On Windows 10 it draws its window with OpenGL, the way Photoshop does, and the graphics driver takes all 10 bits to the screen, in a window as well as in full screen. There is nothing to set in lightcheck. The driver has to offer it, which NVIDIA's do for GeForce cards since 2019 and AMD's with "10-Bit Pixel Format" switched on in their settings.
- On Windows 11 from version 24H2 on, tick "10 bits in windows too" in the settings. That is Windows' own "Automatically manage colour for apps", so it goes for every app on that screen: those that know nothing of colour spaces get their colours right on a wide screen, and those that match colours to the screen's profile themselves may show no more than sRGB while it's on. Without it, setting "Bits per colour" to 10 has lightcheck try OpenGL there too, which some drivers let through and others cut to 8.

Either way your graphics driver has to send the screen 10 bits a colour (in NVIDIA's control panel under Change resolution, "Output color depth"). Where neither way is there, lightcheck sends 8 bits from a window and spreads the rounding, so that skies stay smooth, and all 10 in full screen, where the picture goes to the screen directly. macos does 10 bits in windows too, and so does Linux with Wayland, if the screen and driver do.

"t" shows a test for it: four dark ramps, grey, red, green and blue, each in two strips, the upper one with the steps of 8 bits and the lower one with those of 10, which are a quarter as wide and hard to see, but there. If both strips look the same, 10 bits don't make it to your screen.

"p" shows the picture the way another screen or a printer would, by whichever space or ICC profile you pick, and "g" marks the colours that don't fit there.

A photo's own colour space is always honoured, and one that doesn't say is taken for sRGB, which you can change too.

HDR photos and renders hold light that is brighter than white. On Windows with HDR on, and on a Mac whose screen goes brighter than white, like that of a MacBook Pro, that's how you see them. What is too bright for the screen, and everywhere else what is brighter than white, is rolled off instead of cut off, and the rest of the picture stays as it is. Converting one to a format that has no HDR, like JPEG, does the same.

HDR photos from phones are usually a normal picture with a gain map beside it, which says how much brighter each part gets on a screen that can show it. lightcheck applies these maps, those of iPhones, of Android's Ultra HDR and of the ISO standard, by as much as the screen has room for. Everywhere else you see the normal picture, just as it is, and that's also what converting takes. A file that has it the other way round, with the bright picture as its main one and a map to darken it, is shown without its map. The info says whether a photo has such a map and whether it is shown.

A Mac's screen has the more room above white the darker it is set, and lightcheck asks for it only while such a picture is on the screen, so your other photos and apps look the same as always. With a colour space picked by hand for the screen, it ends at white. On Windows, how bright a screen gets is what the screen says of itself. If bright parts look flat there, Microsoft's free Windows HDR Calibration app sets that right, for every app.

### Converting

"e" opens it: pick a format and click Convert, for the current image, for all in the folder, or for those you select in a list. In that list a click ticks an image and shows it, and shift+click ticks all from the last one to it. The arrow keys go through the images there too, and space ticks the one you are looking at. New files go next to the old ones, or in a folder you pick, and nothing is ever written over. For all in the folder it leaves alone those that are in that format already and would only be compressed once more, whatever quality you pick, and those you made from the others just before. Converted together, a raw file and the camera's JPEG of it get names that tell them apart: IMG_1.CR2 becomes "IMG_1 CR2.heic", and IMG_1.JPG "IMG_1 JPG.heic". The colour space and the bit depth stay what they are, unless you pick others or the format has no room for them. The panel names the space you get, and for several images the one raw files get. A raw file has none of its own to keep, so it becomes Adobe RGB in a file of 8 bits, Display P3 in one of 10 or 12, and ProPhoto RGB in one of 16, but sRGB in the formats that can't name a space, like GIF, BMP and PPM. A picture in ProPhoto RGB goes the same way, as that is so wide that its steps would show in fewer bits. What the photo says about itself (its Exif and XMP) goes along, or all of it but where it was taken, or nothing, in the formats that have a place for it: JPEG, HEIC, AVIF, JPEG XL, WebP, PNG, TIFF, PSD and JPEG 2000. Every new file is read back before it's kept, and one in a format that loses nothing has to give back exactly the pixels that went in.

From a terminal:

```sh
lightcheck --convert jpeg --quality 92 --longest 3000 --to small photos/
lightcheck --convert heic IMG_1234.tif
lightcheck --help
```

That's on Linux. On a Mac the command is "/Applications/lightcheck.app/Contents/MacOS/lightcheck", and in PowerShell on Windows & "$env:LOCALAPPDATA\lightcheck\lightcheck.exe".

### Raw files

A raw file is what the sensor saw, before anything was made of it, so there is no one right way to show it. lightcheck shows the picture the camera itself put in the file right away, and then develops the raw one in that same look: the camera's brightness and colours, but with all the detail, and with the light and colours that the camera's JPEG had to cut off.

The camera doesn't have to be a known one for that. If it is too new or too rare, it gets typical settings, worked out from the photo itself, and if even the way its files are packed is unknown, you still see the camera's own picture, and the info says so.

Raw files convert to every format it writes, like all others. Just not the other way round, nothing can turn a picture back into a raw file.

### Formats

It goes by what is in a file, not by what the file is called. All of these work the same on all three systems:

- Photos: JPEG, HEIC and HEIF, AVIF, JPEG XL, WebP, PNG, TIFF, GIF, BMP, JPEG 2000 and JPEG XR (HDR screenshots from Windows are these). Moving ones play, and files with several pictures have pages.
- Raw files from cameras: Canon (CR3, CR2, CRW), Nikon (NEF, NRW), Sony (ARW, SR2, SRF), Fujifilm (RAF), Panasonic (RW2), Olympus and OM System (ORF, ORI), Leica (RWL), Pentax (PEF), Samsung (SRW), Sigma (X3F), Hasselblad (3FR, FFF), Phase One (IIQ), Leaf (MOS), Sinar (STI), Mamiya (MEF), Kodak (DCR, KDC), Minolta (MRW), Epson (ERF), GoPro (GPR), ARRI (ARI) and everyone's DNG.
- Files of other programs: Photoshop (PSD, PSB), GIMP (XCF), Krita (KRA), OpenRaster (ORA), SVG and comic books (CBZ).
- Film, renders and games: OpenEXR, Radiance HDR, DPX, Cineon and DDS.
- Medicine and science: DICOM, FITS and JPEG-LS.
- Older and rarer ones: TGA, ICO, CUR, ANI, ICNS, PCX, PBM, PGM, PPM, PAM and PFM, QOI, SGI, Sun raster, IFF, XPM, XBM, WBMP and farbfeld.

On a Mac it also opens the few more that macOS itself does, like PICT, KTX, ASTC and PVR.

It writes JPEG, HEIC, AVIF, JPEG XL, WebP, PNG, TIFF, GIF, BMP, ICO, PSD, JPEG 2000, OpenEXR, Radiance HDR, TGA, QOI and PPM. "lightcheck --formats" says what each of them can hold.

### If something goes wrong

Click "Report a problem…" at the bottom of the settings. It opens [the page for that](https://github.com/Erko-IM/lightcheck/issues) in your browser, and if lightcheck has ever crashed, it also shows you the log of it, crash-log.txt, to look at and attach. That one is next to lightcheck's settings and says when it was, which version, system and graphics card you have, where in the code it happened, and the message of the error. Of the file that was being read it only has the ending, never the name or the folder. Nothing is ever sent by itself.

## License

This project is licensed under the GNU General Public License v3.0 (GPL-3.0) - see the [LICENSE](LICENSE) file for details.

This product includes Gain Map technology under license by Adobe.
