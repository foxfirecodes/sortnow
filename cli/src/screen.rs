use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Seek, SeekFrom, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileExt, MetadataExt};
use unicode_width::UnicodeWidthChar;

const ERASE_LINE: &[u8] = b"\x1b[K";

pub struct Screen {
    delimiter: u8,
    displayed: Vec<Vec<u8>>,
    echoed_rows: usize,
}

impl Screen {
    pub fn new(delimiter: u8) -> Self {
        Self {
            delimiter,
            displayed: Vec::new(),
            echoed_rows: 0,
        }
    }

    pub fn input_echoes_here(input: &File) -> bool {
        if !input.is_terminal() {
            return false;
        }
        let stdout = io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .and_then(|fd| File::from(fd).metadata());
        if !matches!((input.metadata(), stdout), (Ok(input), Ok(output)) if input.rdev() == output.rdev())
        {
            return false;
        }
        let mut attributes = MaybeUninit::<libc::termios>::zeroed();
        // The tty can echo line feeds even if other input echo is disabled.
        unsafe {
            libc::tcgetattr(input.as_raw_fd(), attributes.as_mut_ptr()) == 0
                && attributes.assume_init().c_lflag & (libc::ECHO | libc::ECHONL) != 0
        }
    }

    pub fn record_echo(&mut self, input: &[u8]) {
        // The tty moves the cursor when it echoes an Enter key, before read returns.
        self.echoed_rows += input.iter().filter(|&&byte| byte == b'\n').count();
    }

    pub fn redraw(&mut self, sorted: &mut File) -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let (columns, rows) = terminal_size(stdout.as_raw_fd());
        // Leave one row for the cursor and any keyboard input.
        let capacity = rows.saturating_sub(1);
        seek_to_tail(sorted, self.delimiter, capacity)?;
        let mut sorted = BufReader::new(sorted);
        let mut record = Vec::new();
        let mut next = Vec::new();
        for _ in 0..capacity {
            record.clear();
            if sorted.read_until(self.delimiter, &mut record)? == 0 {
                break;
            }
            let record = record.strip_suffix(&[self.delimiter]).unwrap_or(&record);
            next.push(render_row(record, columns));
        }
        let (visible, echoed) = self.visible_rows(capacity);
        let unchanged = visible
            .iter()
            .zip(&next)
            .take_while(|(a, b)| a == b)
            .count();
        let affected = visible.len() + echoed - unchanged;
        let mut frame = Vec::new();
        move_up(&mut frame, affected)?;
        for (offset, row) in next[unchanged..].iter().enumerate() {
            if offset < affected {
                frame.extend_from_slice(ERASE_LINE);
            }
            frame.extend_from_slice(row);
            frame.extend_from_slice(b"\r\n");
        }
        erase_rows(&mut frame, affected.saturating_sub(next.len() - unchanged))?;
        stdout.write_all(&frame)?;
        stdout.flush()?;
        self.displayed = next;
        self.echoed_rows = 0;
        Ok(())
    }

    pub fn finish(&self, sorted: &mut File) -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let (_, rows) = terminal_size(stdout.as_raw_fd());
        let (visible, echoed) = self.visible_rows(rows.saturating_sub(1));
        let occupied = visible.len() + echoed;
        move_up(&mut stdout, occupied)?;
        erase_rows(&mut stdout, occupied)?;
        sorted.rewind()?;
        io::copy(sorted, &mut stdout)?;
        stdout.flush()
    }

    fn visible_rows(&self, capacity: usize) -> (&[Vec<u8>], usize) {
        let echoed = self.echoed_rows.min(capacity);
        let visible = self.displayed.len().min(capacity - echoed);
        (&self.displayed[self.displayed.len() - visible..], echoed)
    }
}

fn seek_to_tail(sorted: &mut File, delimiter: u8, mut rows: usize) -> io::Result<()> {
    if rows == 0 {
        return Ok(());
    }
    // Ignore a trailing delimiter so it doesn't count as an empty row.
    let mut position = sorted.metadata()?.len().saturating_sub(1);
    let mut buffer = [0; 8192];
    while position > 0 {
        let length = position.min(buffer.len() as u64) as usize;
        position -= length as u64;
        let block = &mut buffer[..length];
        sorted.read_exact_at(block, position)?;
        for (index, &byte) in block.iter().enumerate().rev() {
            if byte == delimiter {
                rows -= 1;
                if rows == 0 {
                    sorted.seek(SeekFrom::Start(position + index as u64 + 1))?;
                    return Ok(());
                }
            }
        }
    }
    sorted.rewind()
}

fn move_up(output: &mut impl Write, rows: usize) -> io::Result<()> {
    if rows > 0 {
        write!(output, "\r\x1b[{rows}A")?;
    }
    Ok(())
}

fn erase_rows(output: &mut impl Write, rows: usize) -> io::Result<()> {
    for _ in 0..rows {
        output.write_all(b"\x1b[K\r\n")?;
    }
    move_up(output, rows)
}

fn terminal_size(fd: libc::c_int) -> (usize, usize) {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // TIOCGWINSZ writes the dimensions of this terminal into size.
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col != 0
        && size.ws_row != 0
    {
        return (usize::from(size.ws_col), usize::from(size.ws_row));
    }
    (80, 24)
}

fn render_row(record: &[u8], columns: usize) -> Vec<u8> {
    let mut row = Vec::new();
    let mut column = 0;
    for character in String::from_utf8_lossy(record).chars() {
        if character == '\t' {
            let spaces = (8 - column % 8).min(columns - column);
            row.extend(std::iter::repeat_n(b' ', spaces));
            column += spaces;
        } else if character.is_control() {
            let escaped = character.escape_default().to_string();
            if column + escaped.len() > columns {
                break;
            }
            row.extend(escaped.bytes());
            column += escaped.len();
        } else {
            let width = character.width().unwrap_or(0);
            if column + width > columns {
                break;
            }
            row.extend(character.encode_utf8(&mut [0; 4]).bytes());
            column += width;
        }
    }
    row
}
