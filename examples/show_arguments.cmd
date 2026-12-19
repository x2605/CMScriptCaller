@echo off
rem Shows what a batch file receives from CMScriptCaller. The batch counterpart of
rem show_arguments.ps1.
rem
rem   Right-click on selected files / folders:
rem       %1 %2 ...          = the full paths of everything that is selected
rem       working directory  = the folder that contains the first selected item
rem
rem   Right-click on the empty area of a folder:
rem       no arguments
rem       working directory  = that folder
rem
rem A path arrives in double quotes when it needs them (spaces, ampersands and so on).
rem %~1 is the first argument with such quotes removed; always put your own quotes around it.

setlocal
echo Working directory : %CD%
echo.

if "%~1"=="" (
    echo Nothing was passed, so this was a right-click on the folder background.
    goto done
)

rem More than nine items can be selected, so walk through them with shift instead of %1..%9.
:next
if "%~1"=="" goto done
if exist "%~1\" (
    echo folder  "%~1"
) else (
    echo file    "%~1"    ^(extension: %~x1^)
)
shift
goto next

:done
echo.
pause
