@echo off
rem Opens a command prompt in the folder that was right-clicked.
rem
rem The working directory is already set by CMScriptCaller (the folder itself on a background
rem click, the folder containing the selection otherwise), so there is nothing else to do.
cmd /k
