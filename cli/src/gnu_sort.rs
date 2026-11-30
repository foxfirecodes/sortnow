use std::io;
use std::mem::MaybeUninit;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{env, fs, ptr};

static SIGPIPE_IGNORED: AtomicBool = AtomicBool::new(false);

// Rust's runtime changes SIGPIPE before main. Read the inherited disposition
// at process startup so GNU can retain the caller's broken-pipe behavior.
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
static READ_SIGPIPE: extern "C" fn() = read_sigpipe;

extern "C" fn read_sigpipe() {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();
    // A null action queries the handler without changing it.
    unsafe {
        if libc::sigaction(libc::SIGPIPE, ptr::null(), action.as_mut_ptr()) == 0 {
            SIGPIPE_IGNORED.store(
                action.assume_init().sa_sigaction == libc::SIG_IGN,
                Ordering::Relaxed,
            );
        }
    }
}

pub fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    if SIGPIPE_IGNORED.load(Ordering::Relaxed) {
        // Rust's Command resets SIGPIPE just before running this callback.
        unsafe {
            command.pre_exec(|| {
                if libc::signal(libc::SIGPIPE, libc::SIG_IGN) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
}

pub fn find() -> io::Result<PathBuf> {
    let names = if cfg!(target_os = "macos") {
        ["gsort", "sort"]
    } else {
        ["sort", "gsort"]
    };
    let search_path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    let own_file = fs::metadata(env::current_exe()?)?;
    names
        .into_iter()
        .flat_map(|name| env::split_paths(&search_path).map(move |dir| dir.join(name)))
        .filter_map(|candidate| path::absolute(candidate).ok())
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|file| {
                file.is_file() && (file.dev(), file.ino()) != (own_file.dev(), own_file.ino())
            }) && Command::new(candidate)
                .arg("--version")
                .env("LC_ALL", "C")
                .output()
                .is_ok_and(|output| {
                    output.status.success() && output.stdout.starts_with(b"sort (GNU coreutils) ")
                })
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "GNU coreutils sort is required on PATH (sort or gsort)",
            )
        })
}
