#!/bin/bash
# Runs the generated library launcher from its own folder, since it uses relative paths.
cd "$(dirname "$0")/downloads/books" || { echo "Library not found. Download a book first."; exit 1; }
exec ./start_library.sh
