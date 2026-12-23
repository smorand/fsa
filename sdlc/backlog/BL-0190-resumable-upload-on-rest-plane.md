---
Id: BL-0190
Title: Add a resumable upload to the /api/fs REST plane
Nature: FEAT
Source: analysis of the android-file-classifier FSA backend (2026-12-23)
Created: 2026-12-23
---

## What
`POST /api/fs/{mount_id}/upload` is one multipart request: a cut connection restarts the whole file.
Add a resumable mode, in the spirit of Google Drive resumable uploads: open a session, send chunks,
ask how many bytes the server holds, resume from that offset, commit atomically at the end.

## Why
The Android app File Classifier sends photos, recordings and PDFs from a phone on a weak network.
Without resume, each failure re-sends everything, and a large file may never finish.

## Notes
- Client today: a failed upload is simply redone in full (no blocker for the first Android release).
- Session state must count against the project quota only once the file is committed.
- Keep the one shot multipart route unchanged.
