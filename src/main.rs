use blockdiff::{block_padding_size, format_size, BDiffHeader, DiffRange};
use clap::{Parser, Subcommand};
use nix::fcntl::copy_file_range;
use std::fs::File;
use std::io::{Error, Read, Seek, Write};
use std::os::fd::AsRawFd;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a block-level diff between two files
    Create {
        /// Path where to write the bdiff output
        bdiff_output: String,
        /// Path to the target file to diff
        target_file: String,
        /// Path to the base file to compare against (optional)
        #[arg(long)]
        base: Option<String>,
    },
    /// Apply a block-level diff to create a new file
    Apply {
        /// Path to the bdiff file to apply
        bdiff_input: String,
        /// Path where to create the target file
        target_file: String,
        /// Path to the base file (optional)
        #[arg(long)]
        base: Option<String>,
    },
    /// View header information & extent map from a bdiff file
    View {
        /// Path to the bdiff file to inspect
        bdiff_input: String,
        /// Optional hex offset to filter ranges around (±1MB)
        offset: Option<String>,
    },
}

fn get_different_ranges(
    target_file: &str,
    base_file: Option<&str>,
) -> Result<Vec<DiffRange>, Error> {
    let mut diff_ranges = Vec::new();

    // Get fiemap for target file
    let mut target_extents: Vec<_> = fiemap::fiemap(target_file)?.collect::<Result<Vec<_>, _>>()?;
    target_extents.sort_by_key(|e| e.fe_logical);

    // Check for any unsafe/unsupported flags
    for extent in &target_extents {
        use fiemap::FiemapExtentFlags as Flags;

        let unsafe_flags = [
            (
                Flags::DELALLOC,
                "File has pending delayed allocations. Please sync file and try again",
            ),
            (
                Flags::UNWRITTEN,
                "File has unwritten extents. Please sync file and try again",
            ),
            (
                Flags::NOT_ALIGNED,
                "File has unaligned extents. Please sync file and try again",
            ),
            (
                Flags::UNKNOWN,
                "Data location is unknown which is not supported",
            ),
            (
                Flags::ENCODED,
                "File contains encoded data which is not supported",
            ),
            (
                Flags::DATA_ENCRYPTED,
                "File contains encrypted data which is not supported",
            ),
        ];

        for (flag, message) in unsafe_flags {
            if extent.fe_flags.contains(flag) {
                return Err(Error::new(
                    std::io::ErrorKind::Other,
                    format!(
                        "Unsafe file state: extent at offset {:#x} has {:?} flag. {}.",
                        extent.fe_logical, flag, message
                    ),
                ));
            }
        }
    }

    // If no base file, return all non-empty extents
    if base_file.is_none() {
        for extent in target_extents {
            diff_ranges.push(DiffRange {
                logical_offset: extent.fe_logical,
                length: extent.fe_length,
            });
        }
        return Ok(diff_ranges);
    }

    // Get fiemap for base file
    let mut base_extents: Vec<_> =
        fiemap::fiemap(base_file.unwrap())?.collect::<Result<Vec<_>, _>>()?;
    base_extents.sort_by_key(|e| e.fe_logical);

    let total_size: u64 = target_extents.iter().map(|e| e.fe_length).sum();
    println!("Size of target file: {}", format_size(total_size));

    let total_size: u64 = base_extents.iter().map(|e| e.fe_length).sum();
    println!("Size of base file: {}", format_size(total_size));

    let extent_end = |e: &fiemap::FiemapExtent| e.fe_logical + e.fe_length;

    let mut i = 0;

    'target_loop: for target_extent in target_extents {
        let mut current_start = target_extent.fe_logical;
        let mut current_remaining = target_extent.fe_length;

        if !target_extent
            .fe_flags
            .contains(fiemap::FiemapExtentFlags::SHARED)
        {
            diff_ranges.push(DiffRange {
                logical_offset: current_start,
                length: current_remaining,
            });
            continue;
        }

        while current_remaining > 0 {
            while i < base_extents.len() && extent_end(&base_extents[i]) <= current_start {
                i += 1;
            }
            if i >= base_extents.len() {
                diff_ranges.push(DiffRange {
                    logical_offset: current_start,
                    length: current_remaining,
                });
                continue 'target_loop;
            }

            let base_extent = &base_extents[i];
            let base_start = base_extent.fe_logical;
            let base_end = extent_end(base_extent);

            if base_start > current_start {
                let gap_len = (base_start - current_start).min(current_remaining);
                diff_ranges.push(DiffRange {
                    logical_offset: current_start,
                    length: gap_len,
                });
                current_start += gap_len;
                current_remaining -= gap_len;
                if current_remaining == 0 {
                    continue 'target_loop;
                }
            }

            let overlap_start = current_start.max(base_start);
            let overlap_end = (current_start + current_remaining).min(base_end);

            if overlap_start >= overlap_end {
                diff_ranges.push(DiffRange {
                    logical_offset: current_start,
                    length: current_remaining,
                });
                continue 'target_loop;
            }

            let current_physical_start =
                target_extent.fe_physical + (overlap_start - target_extent.fe_logical);
            let base_physical_start =
                base_extent.fe_physical + (overlap_start - base_extent.fe_logical);
            let overlap_len = overlap_end - overlap_start;

            if current_physical_start == base_physical_start {
                current_start = overlap_end;
                current_remaining -= overlap_len;
            } else {
                diff_ranges.push(DiffRange {
                    logical_offset: overlap_start,
                    length: overlap_len,
                });
                current_start = overlap_end;
                current_remaining -= overlap_len;
            }

            if overlap_end == base_end {
                i += 1;
            }
        }
    }

    Ok(diff_ranges)
}

fn copy_range(
    src_fd: std::os::unix::io::RawFd,
    mut src_offset: Option<&mut i64>,
    dst_fd: std::os::unix::io::RawFd,
    mut dst_offset: Option<&mut i64>,
    length: usize,
) -> Result<usize, Error> {
    let mut copied_total = 0;

    while copied_total < length {
        let copied = copy_file_range(
            src_fd,
            src_offset.as_deref_mut(),
            dst_fd,
            dst_offset.as_deref_mut(),
            length - copied_total,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;

        if copied == 0 {
            return Err(Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!(
                    "Unexpected EOF: copied {} bytes, expected {}",
                    copied_total, length
                ),
            ));
        }

        copied_total += copied;
    }

    Ok(copied_total)
}

fn create_diff(
    bdiff_output: &str,
    target_file: &str,
    base_file: Option<&str>,
) -> Result<(), Error> {
    let target = File::open(target_file).map_err(|e| {
        Error::new(
            e.kind(),
            format!("Failed to open target file '{}': {}", target_file, e),
        )
    })?;

    nix::unistd::fsync(target.as_raw_fd()).map_err(|e| Error::new(std::io::ErrorKind::Other, e))?;

    let base = if let Some(base) = base_file {
        File::open(base).map_err(|e| {
            Error::new(
                e.kind(),
                format!("Failed to open base file '{}': {}", base, e),
            )
        })?
    } else {
        File::open(target_file).map_err(|e| {
            Error::new(
                e.kind(),
                format!("Failed to open target file '{}': {}", target_file, e),
            )
        })?
    };
    let target_size = target.metadata()?.len();
    let base_size = base.metadata()?.len();

    let diff_ranges = get_different_ranges(target_file, base_file)?;
    let total_size: u64 = diff_ranges.iter().map(|range| range.length).sum();
    println!("Size of blockdiff: {}", format_size(total_size));

    let mut diff_out = File::create(bdiff_output).map_err(|e| {
        Error::new(
            e.kind(),
            format!("Failed to create bdiff file '{}': {}", bdiff_output, e),
        )
    })?;

    let header = BDiffHeader::new(target_size, base_size, diff_ranges);
    header.write_to(&mut diff_out)?;

    let padding_size = block_padding_size(header.serialized_size()?);
    diff_out.write_all(&vec![0u8; padding_size])?;

    for range in &header.ranges {
        let mut off_in = range.logical_offset as i64;

        let copied = copy_range(
            target.as_raw_fd(),
            Some(&mut off_in),
            diff_out.as_raw_fd(),
            None,
            range.length as usize,
        )?;

        if copied != range.length as usize {
            return Err(Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!(
                    "Failed to copy all requested bytes for range {:?}: copied {} bytes, expected {}",
                    range, copied, range.length
                ),
            ));
        }
    }

    println!("Successfully created blockdiff file at {}", bdiff_output);

    Ok(())
}

fn apply_diff(bdiff_input: &str, target_file: &str, base_file: Option<&str>) -> Result<(), Error> {
    let mut diff_in = File::open(bdiff_input).map_err(|e| {
        Error::new(
            e.kind(),
            format!("Failed to open bdiff file '{}': {}", bdiff_input, e),
        )
    })?;
    let header = BDiffHeader::read_from(&mut diff_in)?;

    let target = File::options()
        .write(true)
        .create(true)
        .open(target_file)
        .map_err(|e| {
            Error::new(
                e.kind(),
                format!("Failed to create target file '{}': {}", target_file, e),
            )
        })?;

    if let Some(base) = base_file {
        let src = File::open(base).map_err(|e| {
            Error::new(
                e.kind(),
                format!("Failed to open base file '{}': {}", base, e),
            )
        })?;
        let total_len = src.metadata()?.len() as usize;
        let copied = copy_range(src.as_raw_fd(), None, target.as_raw_fd(), None, total_len)?;

        if copied != total_len {
            return Err(Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!(
                    "Failed to create target file {} as copy of base file {}: copied {} bytes, expected {}",
                    target_file, base, copied, total_len
                ),
            ));
        }

        println!(
            "Initialized target file as reflink copy of base file at: {}",
            target_file
        );

        if header.target_size != header.base_size {
            println!(
                "Note: target file size differs from base file size: {} -> {}",
                format_size(header.base_size),
                format_size(header.target_size)
            );
            target.set_len(header.target_size)?;
        }
    } else {
        target.set_len(header.target_size)?;
        println!(
            "Initialized target file as empty sparse file of size {} at: {}",
            format_size(header.target_size),
            target_file
        );
    }

    let padding_size = block_padding_size(header.serialized_size()?);
    diff_in.seek(std::io::SeekFrom::Current(padding_size as i64))?;

    for range in header.ranges {
        let mut off_out = range.logical_offset as i64;
        let copied = copy_range(
            diff_in.as_raw_fd(),
            None,
            target.as_raw_fd(),
            Some(&mut off_out),
            range.length as usize,
        )?;

        if copied != range.length as usize {
            return Err(Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!(
                    "Failed to copy all requested bytes for range {:?}: copied {} bytes, expected {}",
                    range, copied, range.length
                ),
            ));
        }
    }

    println!("Successfully applied {} to target file", bdiff_input);

    Ok(())
}

fn debug_viewer(input_file: &str, offset_str: Option<&str>) -> Result<(), Error> {
    let filter_offset = if let Some(off_str) = offset_str {
        let cleaned = off_str.trim_start_matches("0x");
        Some(u64::from_str_radix(cleaned, 16).map_err(|e| {
            Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Invalid hex offset: {}", e),
            )
        })?)
    } else {
        None
    };

    if input_file.ends_with(".bdiff") {
        let diff_in = File::open(input_file).map_err(|e| {
            Error::new(
                e.kind(),
                format!("Failed to open bdiff file '{}': {}", input_file, e),
            )
        })?;
        let header = BDiffHeader::read_from(diff_in)?;

        println!("BDiff File: {}", input_file);
        println!("Magic: {:?}", String::from_utf8_lossy(&header.magic));
        println!("Target file size: {}", format_size(header.target_size));
        println!("Base file size: {}", format_size(header.base_size));
        println!("Number of ranges: {}", header.ranges.len());

        let total_diff_size: u64 = header.ranges.iter().map(|r| r.length).sum();
        println!("Total diff size: {}", format_size(total_diff_size));

        println!("\nRanges:");
        if let Some(offset) = filter_offset {
            let containing_idx = header
                .ranges
                .iter()
                .position(|r| r.logical_offset <= offset && offset < r.logical_offset + r.length);

            if let Some(idx) = containing_idx {
                let start_idx = idx.saturating_sub(3);
                let end_idx = (idx + 4).min(header.ranges.len());

                for i in start_idx..end_idx {
                    let range = &header.ranges[i];
                    println!(
                        "  {}{}: offset={:#x} length={:#x} ({})",
                        if i == idx { ">" } else { " " },
                        i,
                        range.logical_offset,
                        range.length,
                        format_size(range.length)
                    );
                }
            } else {
                println!("  No range contains offset {:#x}", offset);
            }
        } else {
            for (i, range) in header.ranges.iter().enumerate() {
                println!(
                    "  {}: offset={:#x} length={:#x} ({})",
                    i,
                    range.logical_offset,
                    range.length,
                    format_size(range.length)
                );
            }
        }
    } else {
        println!("File: {}", input_file);

        let mut extents: Vec<_> = fiemap::fiemap(input_file)?.collect::<Result<Vec<_>, _>>()?;
        extents.sort_by_key(|e| e.fe_logical);

        let total_size: u64 = extents.iter().map(|e| e.fe_length).sum();
        println!("Total file size: {}", format_size(total_size));
        println!("Number of extents: {}", extents.len());

        println!("\nExtents:");
        if let Some(offset) = filter_offset {
            let containing_idx = extents
                .iter()
                .position(|e| e.fe_logical <= offset && offset < e.fe_logical + e.fe_length);

            if let Some(idx) = containing_idx {
                let start_idx = idx.saturating_sub(3);
                let end_idx = (idx + 4).min(extents.len());

                for i in start_idx..end_idx {
                    let extent = &extents[i];
                    println!(
                        "  {}{}: logical={:#x} physical={:#x} length={:#x} ({}) flags={:?}",
                        if i == idx { ">" } else { " " },
                        i,
                        extent.fe_logical,
                        extent.fe_physical,
                        extent.fe_length,
                        format_size(extent.fe_length),
                        extent.fe_flags
                    );
                }
            } else {
                println!("  No extent contains offset {:#x}", offset);
            }
        } else {
            for (i, extent) in extents.iter().enumerate() {
                println!(
                    "  {}: logical={:#x} physical={:#x} length={:#x} ({}) flags={:?}",
                    i,
                    extent.fe_logical,
                    extent.fe_physical,
                    extent.fe_length,
                    format_size(extent.fe_length),
                    extent.fe_flags
                );
            }
        }
    }

    Ok(())
}

fn main() -> Result<(), Error> {
    let cli = Cli::parse();

    match &cli.command {
        Commands::Create {
            bdiff_output,
            target_file,
            base,
        } => create_diff(bdiff_output, target_file, base.as_deref()),
        Commands::Apply {
            bdiff_input,
            target_file,
            base,
        } => apply_diff(bdiff_input, target_file, base.as_deref()),
        Commands::View {
            bdiff_input,
            offset,
        } => debug_viewer(bdiff_input, offset.as_deref()),
    }
}
