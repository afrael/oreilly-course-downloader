@echo off
rem Runs the generated library launcher from its own folder, since it uses relative paths.
cd /d "%~dp0downloads\books" || (echo Library not found. Download a book first. & pause & exit /b 1)
call start_library.bat
