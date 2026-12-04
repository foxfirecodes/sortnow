![demo](.github/demo.svg)

# sortnow

`sortnow` runs GNU `sort` and redraws the sorted result while records arrive on an interactive terminal.

```sh
tail -f events.log | sortnow
sortnow -t, -k2,2n < scores.csv > ranked.csv
sortnow -n
```

In the last example, enter a number per line and press Ctrl-D to finish. The preview grows from the cursor and updates its own rows in place. Once the sorted results exceed the window, the preview shows the last rows in sorted order. Earlier terminal output scrolls into the usual scrollback. At EOF the terminal prints the full sorted result, including the rows that were above the preview and any unterminated last record. `-z` uses NUL delimiters and previews one record per row.

With redirected stdout or `TERM=dumb`, `sortnow` hands the original invocation to GNU `sort`. GNU also handles check mode, explicit output files, help, version, and legacy `+POS` key syntax directly. Live mode works with stdin and named pipes. Each refresh runs GNU `sort` on the accumulated records, using temporary files to hold the input and output.

GNU coreutils must be on `PATH` as `sort` or `gsort`. On macOS, Homebrew’s `coreutils` package provides `gsort`.

The producer needs to flush its output for results to appear live. On macOS, the system `du` buffers its output when writing to a pipe. Set `STDBUF1=L` on `du` to flush each line. [macOS stdio buffering](https://man.freebsd.org/cgi/man.cgi?query=setbuf&sektion=3&manpath=macOS+26.7)

```sh
STDBUF1=L /usr/bin/du -sh ~/code/* | sortnow -h
```

## Build and verify

```sh
mise trust mise.toml
mise install
mise exec -- cargo build --locked
python3 -B -m unittest discover -s cli/tests
mise run dist
```

`mise run dist` builds the four Linux and macOS executables referenced by `devplay.toml`.
