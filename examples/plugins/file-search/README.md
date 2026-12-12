# File Search

`thispi_find_file` searches workspace filenames for a case-insensitive substring. The walk skips `.git`, `target`, `node_modules` and links, limits itself to 5,000 directory entries, and reports up to 50 paths. Cancellation stops the walk between entries. It searches names and never reads file contents.
