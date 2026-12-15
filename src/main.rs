//! sigmaos-nvme — CLI over the NVMe controller model.
//!
//! The controller implements the NVMe 1.4 submission/completion queue and
//! command model in userspace; state persists to a device image file
//! (`create` initializes it, every mutation is saved back).
//!
//! Commands:
//!   create --model M --serial S      initialize device image
//!   ns add <nsid> <blocks>           add a namespace (blocks of 512B)
//!   ns list | ns info <nsid>
//!   q create <qid> <size>            create an I/O queue pair
//!   q list
//!   read <qid> <nsid> <lba> <count>  read blocks, prints hex
//!   write <qid> <nsid> <lba> <count> <hex>   write blocks (hex = count*1024 chars)
//!   flush <qid> <nsid>
//!   identify <qid> [nsid]
//!   enable | disable
//!   stats
//!
//! Device image: `--device PATH`, `$SIGMAOS_NVME_DEVICE`, else
//! `$XDG_STATE_HOME/sigmaos/nvme-device.db`.

use nvme::{hex_decode, hex_encode, NvmeCommand, NvmeController, NvmeNamespace};
use std::path::PathBuf;
use std::process::ExitCode;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-nvme: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-nvme [--device PATH] <command>\n\
         \n\
         commands:\n\
         \x20 create --model M --serial S\n\
         \x20 ns add <nsid> <blocks> | ns list | ns info <nsid>\n\
         \x20 q create <qid> <size> | q list\n\
         \x20 read <qid> <nsid> <lba> <count>\n\
         \x20 write <qid> <nsid> <lba> <count> <hex>\n\
         \x20 flush <qid> <nsid>\n\
         \x20 identify <qid> [nsid]\n\
         \x20 enable | disable\n\
         \x20 stats";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn device_path(args: &[String]) -> Result<(PathBuf, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_NVME_DEVICE")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .ok()
                .map(|d| PathBuf::from(d).join("sigmaos/nvme-device.db"))
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/state/sigmaos/nvme-device.db"))
        })
        .unwrap_or_else(|| PathBuf::from("nvme-device.db"));
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--device" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--device requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((path, rest))
}

fn arg_at(args: &[String], i: usize) -> &str {
    args.get(i).map(String::as_str).unwrap_or("")
}

fn num<T>(s: &str) -> T
where
    T: std::str::FromStr,
{
    match s.parse() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("sigmaos-nvme: bad number {s:?}");
            std::process::exit(1);
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let (path, rest) = match device_path(&args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let mut ctrl = match NvmeController::load_from(&path) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let (cmd, rest) = match rest.split_first() {
        Some((c, sub)) => (c.as_str(), sub),
        None => usage(),
    };
    if cmd == "create" {
        let mut model = String::new();
        let mut serial = String::new();
        let mut it = rest.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--model" => model = it.next().cloned().unwrap_or_default(),
                "--serial" => serial = it.next().cloned().unwrap_or_default(),
                _ => {}
            }
        }
        if model.is_empty() || serial.is_empty() {
            return fail("create requires --model and --serial");
        }
        ctrl = NvmeController::new(model, serial);
    }

    let mut dirty = false;
    match cmd {
        "create" => {
            dirty = true;
        }
        "ns" => match rest.first().map(String::as_str) {
            Some("add") => {
                let nsid = num::<u32>(arg_at(rest, 1));
                let blocks = num::<u64>(arg_at(rest, 2));
                ctrl.add_namespace(NvmeNamespace::new(nsid, blocks));
                dirty = true;
            }
            Some("list") => {
                for ns in ctrl.namespaces() {
                    println!(
                        "nsid={} block_count={} block_size={}",
                        ns.nsid, ns.block_count, ns.block_size
                    );
                }
            }
            Some("info") => {
                let nsid = num::<u32>(arg_at(rest, 1));
                match ctrl.namespace(nsid) {
                    Some(ns) => println!(
                        "nsid={} block_count={} block_size={} stored_blocks={}",
                        ns.nsid,
                        ns.block_count,
                        ns.block_size,
                        ns.blocks().count()
                    ),
                    None => return fail(format!("no namespace {nsid}")),
                }
            }
            _ => usage(),
        },
        "q" => match rest.first().map(String::as_str) {
            Some("create") => {
                let qid = num::<u16>(arg_at(rest, 1));
                let size = num::<u16>(arg_at(rest, 2));
                if let Err(e) = ctrl.create_queue(qid, size) {
                    return fail(e);
                }
                dirty = true;
            }
            Some("list") => {
                for q in ctrl.queues() {
                    println!(
                        "qid={} size={} sq_tail={} sq_head={} cq_head={} phase={}",
                        q.qid, q.size, q.sq_tail, q.sq_head, q.cq_head, q.cq_phase
                    );
                }
            }
            _ => usage(),
        },
        "read" | "write" | "flush" | "identify" => {
            let qid = num::<u16>(arg_at(rest, 0));
            let nsid_arg = arg_at(rest, 1);
            let nsid = if nsid_arg.is_empty() {
                0
            } else {
                num::<u32>(nsid_arg)
            };
            if cmd != "identify" && nsid_arg.is_empty() {
                return fail(format!("{cmd} requires <nsid>"));
            }
            let cid: u16 = 1;
            let cmd_struct = match cmd {
                "read" => {
                    let lba = num::<u64>(arg_at(rest, 2));
                    let count = num::<u32>(arg_at(rest, 3));
                    NvmeCommand::read(cid, nsid, lba, count)
                }
                "write" => {
                    let lba = num::<u64>(arg_at(rest, 2));
                    let count = num::<u32>(arg_at(rest, 3));
                    let hex = arg_at(rest, 4);
                    let data = match hex_decode(hex) {
                        Ok(d) => d,
                        Err(e) => return fail(format!("bad hex payload: {e}")),
                    };
                    if data.len() != count as usize * nvme::BLOCK_SIZE {
                        return fail(format!(
                            "payload {} bytes, expected {} ({} blocks × {}B)",
                            data.len(),
                            count as usize * nvme::BLOCK_SIZE,
                            count,
                            nvme::BLOCK_SIZE
                        ));
                    }
                    NvmeCommand::write(cid, nsid, lba, count, data)
                }
                "flush" => NvmeCommand::flush(cid, nsid),
                _ => NvmeCommand::identify(cid, nsid),
            };
            match ctrl.process_command(qid, cmd_struct) {
                Ok(cqe) => {
                    if !cqe.is_success() {
                        return fail(format!(
                            "command failed: status=0x{:04x} cid={}",
                            cqe.status, cqe.cid
                        ));
                    }
                    if !cqe.data_result.is_empty() {
                        println!("{}", hex_encode(&cqe.data_result));
                    } else {
                        println!("ok cid={} sq_head={}", cqe.cid, cqe.sq_head);
                    }
                }
                Err(e) => return fail(e),
            }
            dirty = true;
        }
        "enable" => {
            ctrl.enabled = true;
            dirty = true;
        }
        "disable" => {
            ctrl.enabled = false;
            dirty = true;
        }
        "stats" => {
            println!("model={} serial={}", ctrl.model_number, ctrl.serial_number);
            println!("enabled={}", ctrl.enabled);
            println!("namespaces={}", ctrl.namespaces().count());
            println!("queues={}", ctrl.queues().count());
            for ns in ctrl.namespaces() {
                println!(
                    "  ns {}: {} blocks × {}B, {} stored",
                    ns.nsid,
                    ns.block_count,
                    ns.block_size,
                    ns.blocks().count()
                );
            }
        }
        _ => usage(),
    }

    if dirty {
        if let Err(e) = ctrl.save_to(&path) {
            return fail(format!("cannot save {}: {e}", path.display()));
        }
    }
    ExitCode::SUCCESS
}
