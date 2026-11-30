use crate::{
    gnu_sort,
    options::{FileList, LiveOptions},
    screen::Screen,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::unix::{ffi::OsStringExt, fs::FileTypeExt, process::CommandExt};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

const FRAME_INTERVAL: Duration = Duration::from_millis(80);

struct Source {
    path: Option<OsString>,
    spool: File,
}

struct Snapshot {
    sorted: File,
    stderr: Vec<u8>,
    status: ExitStatus,
}

struct Invocation<'a> {
    program: &'a Path,
    args: Vec<OsString>,
    auxiliary_files: Vec<File>,
}

pub fn run(
    program: &Path,
    args: &[OsString],
    options: LiveOptions,
) -> io::Result<Option<ExitStatus>> {
    let mut invocation = Invocation {
        program,
        args: args.to_vec(),
        auxiliary_files: Vec::new(),
    };
    let mut sources = Vec::new();
    if let Some(list) = options.file_list {
        if !options.operands.is_empty() {
            return Ok(None);
        }
        invocation.prepare_file_list(list, &mut sources)?;
    } else {
        let mut stdin_added = false;
        if options.operands.is_empty() {
            sources.push(Source::new(None)?);
        }
        for index in options.operands {
            let operand = &mut invocation.args[index];
            if operand == "-" {
                if !stdin_added {
                    sources.push(Source::new(None)?);
                    stdin_added = true;
                }
            } else {
                prepare_operand(operand, &mut sources)?;
            }
        }
    }
    if sources.is_empty() {
        return Ok(None);
    }
    if options.seed_random {
        // Reuse one seed so adding a record doesn't reorder old random keys.
        let mut seed = tempfile::tempfile()?;
        io::copy(&mut File::open("/dev/urandom")?.take(32), &mut seed)?;
        let option = format!("--random-source=/dev/fd/{}", seed.as_raw_fd());
        invocation.args.insert(0, option.into());
        invocation.auxiliary_files.push(seed);
    }

    // GNU draws debug annotations as newline-separated rows even with -z.
    let output_delimiter = if options.debug {
        b'\n'
    } else {
        options.delimiter
    };
    let mut screen = Screen::new(output_delimiter);
    // An empty prefix lets GNU report option or file errors before input arrives.
    let mut snapshot = invocation.snapshot(&mut sources)?;
    if !snapshot.status.success() {
        return snapshot.finish(&mut screen).map(Some);
    }
    screen.redraw(&mut snapshot.sorted)?;
    let mut next_frame = Instant::now();
    let mut dirty = false;
    let mut buffer = [0; 64 * 1024];

    for index in 0..sources.len() {
        let mut input = sources[index].open()?;
        let echo = Screen::input_echoes_here(&input);
        let mut partial_record = Vec::new();
        loop {
            if dirty && Instant::now() >= next_frame {
                snapshot = invocation.snapshot(&mut sources)?;
                if !snapshot.status.success() {
                    return snapshot.finish(&mut screen).map(Some);
                }
                screen.redraw(&mut snapshot.sorted)?;
                next_frame = Instant::now() + FRAME_INTERVAL;
                dirty = false;
            }
            if !input_ready(input.as_raw_fd(), dirty.then_some(next_frame))? {
                continue;
            }
            let size = match input.read(&mut buffer) {
                Ok(size) => size,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if size == 0 {
                if !partial_record.is_empty() {
                    sources[index].spool.write_all(&partial_record)?;
                    dirty = true;
                }
                break;
            }
            let chunk = &buffer[..size];
            if echo {
                screen.record_echo(chunk);
            }
            if let Some(end) = chunk.iter().rposition(|&byte| byte == options.delimiter) {
                let (complete, partial) = chunk.split_at(end + 1);
                sources[index].spool.write_all(&partial_record)?;
                sources[index].spool.write_all(complete)?;
                partial_record.clear();
                partial_record.extend_from_slice(partial);
                dirty = true;
            } else {
                partial_record.extend_from_slice(chunk);
            }
        }
        // Opening the next named stream can block, so publish this source first.
        if dirty && index + 1 < sources.len() {
            snapshot = invocation.snapshot(&mut sources)?;
            if !snapshot.status.success() {
                return snapshot.finish(&mut screen).map(Some);
            }
            screen.redraw(&mut snapshot.sorted)?;
            next_frame = Instant::now() + FRAME_INTERVAL;
            dirty = false;
        }
    }
    if dirty {
        snapshot = invocation.snapshot(&mut sources)?;
    }
    snapshot.finish(&mut screen).map(Some)
}

fn prepare_operand(operand: &mut OsString, sources: &mut Vec<Source>) -> io::Result<()> {
    if fs::metadata(&*operand).is_ok_and(|metadata| {
        let kind = metadata.file_type();
        kind.is_fifo() || kind.is_char_device()
    }) {
        let source = Source::new(Some(operand.clone()))?;
        *operand = format!("/dev/fd/{}", source.spool.as_raw_fd()).into();
        sources.push(source);
    }
    Ok(())
}

impl Source {
    fn new(path: Option<OsString>) -> io::Result<Self> {
        Ok(Self {
            path,
            spool: tempfile::tempfile()?,
        })
    }

    fn open(&self) -> io::Result<File> {
        match &self.path {
            Some(path) => File::open(path).map_err(|error| {
                io::Error::new(error.kind(), format!("could not open {path:?}: {error}"))
            }),
            None => io::stdin().as_fd().try_clone_to_owned().map(File::from),
        }
    }
}

impl Invocation<'_> {
    fn prepare_file_list(&mut self, spec: FileList, sources: &mut Vec<Source>) -> io::Result<()> {
        let from_stdin = spec.path == "-";
        let data = if from_stdin {
            let mut data = Vec::new();
            io::stdin().lock().read_to_end(&mut data)?;
            data
        } else if fs::metadata(&spec.path).is_ok_and(|file| file.is_file()) {
            match fs::read(&spec.path) {
                Ok(data) => data,
                Err(_) => return Ok(()), // Let GNU report the error with the original path.
            }
        } else {
            return Ok(());
        };
        let names = data.strip_suffix(b"\0").unwrap_or(&data);
        let names = names.split(|&byte| byte == 0);
        let mut paths = Vec::new();
        if names.clone().all(|name| !name.is_empty() && name != b"-") {
            for name in names {
                let mut path = OsString::from_vec(name.to_vec());
                prepare_operand(&mut path, sources)?;
                paths.push(path);
            }
        }
        if sources.is_empty() {
            if from_stdin {
                // Replay the already-read list so GNU can handle it unchanged.
                let mut replay = tempfile::tempfile()?;
                replay.write_all(&data)?;
                replay.rewind()?;
                return Err(gnu_sort::command(self.program)
                    .args(&self.args)
                    .stdin(replay)
                    .exec());
            }
            return Ok(());
        }
        let mut list = tempfile::tempfile()?;
        for path in paths {
            list.write_all(path.as_encoded_bytes())?;
            list.write_all(b"\0")?;
        }
        let option = format!("--files0-from=/dev/fd/{}", list.as_raw_fd());
        self.args.splice(spec.args, [option.into()]);
        self.auxiliary_files.push(list);
        Ok(())
    }

    fn snapshot(&mut self, sources: &mut [Source]) -> io::Result<Snapshot> {
        let mut command = gnu_sort::command(self.program);
        let sorted = tempfile::tempfile()?;
        command
            .args(&self.args)
            .stdin(Stdio::inherit())
            .stdout(sorted.try_clone()?);
        let mut named_fds = Vec::new();
        for file in &mut self.auxiliary_files {
            file.rewind()?;
            named_fds.push(file.as_raw_fd());
        }
        for source in &mut *sources {
            source.spool.rewind()?;
            if source.path.is_some() {
                named_fds.push(source.spool.as_raw_fd());
            } else {
                command.stdin(source.spool.try_clone()?);
            }
        }
        if !named_fds.is_empty() {
            // The child opens these anonymous files through /dev/fd.
            unsafe {
                command.pre_exec(move || {
                    for &fd in &named_fds {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        let output = command.output()?;
        for source in sources {
            source.spool.seek(SeekFrom::End(0))?;
        }
        Ok(Snapshot {
            sorted,
            stderr: output.stderr,
            status: output.status,
        })
    }
}

impl Snapshot {
    fn finish(mut self, screen: &mut Screen) -> io::Result<ExitStatus> {
        screen.finish(&mut self.sorted)?;
        io::stderr().lock().write_all(&self.stderr)?;
        Ok(self.status)
    }
}

fn input_ready(fd: RawFd, deadline: Option<Instant>) -> io::Result<bool> {
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let timeout = deadline.map_or(-1, |deadline| {
            let millis = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            (millis as i32).max(1)
        });
        // poll writes into the initialized, single-entry descriptor array.
        match unsafe { libc::poll(&mut descriptor, 1, timeout) } {
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            count => return Ok(count > 0),
        }
    }
}
