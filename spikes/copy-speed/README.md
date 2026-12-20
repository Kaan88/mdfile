# Copy speed (2026-12-20)

Throwaway benchmark behind [docs/spikes/copy-speed.md](../../docs/spikes/copy-speed.md).
It compares Explorer's engine (`IFileOperation`), plain `CopyFile2` one at a time and 8 or 16
at a time, PLAN §5.4's earlier temporary-name design, rustyfiles' engine, `robocopy /MT:16` and
FastCopy's `fcp.exe`. Each copy runs in its own process; every copy of the warm-up round is
compared with its source by name and content, later rounds by count and size.

- rustyfiles (MIT) is compiled from its own files, unmodified, at `2916fe12`. Clone it first:
  `git clone https://github.com/gelenmedya/rustyfiles ext/rustyfiles && git -C ext/rustyfiles checkout 2916fe12`
  (`ext/` is ignored). Read it before building; it is not part of mdfile.
- `FCP` must point at a copy of `fcp.exe` (FastCopy is not redistributable; the owner's
  install was used).
- `copybench make <dir>` writes about 3.2 GB of test files. `copybench run <data> <dest>
  <journal dir> <rounds> <sets> <engines>` runs the comparison; see `main.rs`.
