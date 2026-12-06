LightWrite for Windows

Unzip anywhere and run lightwrite.exe. Nothing is installed; settings and recent files are kept
in %APPDATA%\LightWrite.

Explorer integration ("Open with", and the context menu items "LightWriteで開く" and
"LightWriteでGrep"; on Windows 11 they are under "Show more options"):

    lightwrite.exe --register      add the entries for the current user (no administrator rights)
    lightwrite.exe --unregister    remove them

Run --register again after moving lightwrite.exe. Add --quiet to skip the confirmation message.
