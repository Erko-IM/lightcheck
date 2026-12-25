Installed with one line in a terminal, lightcheck opens without the macOS and Windows warnings about apps that aren't signed. On a Mac or Linux (x86_64):

```sh
curl -fsSL https://raw.githubusercontent.com/Erko-IM/lightcheck/main/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Erko-IM/lightcheck/main/install.ps1 | iex
```

The files below work too, but macOS and Windows warn about them once when they're downloaded with a browser. The [README](https://github.com/Erko-IM/lightcheck#readme) says how to get past that.
