//! Local diagnostic traces from the game thread. No per-eye I/O or background DLL threads.
use super::V4;
use cvr_rig::monowire::{ACTIVE_CFG, RAW};
use std::io::{BufWriter, Write};
use std::sync::{atomic::Ordering, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const LIMIT: u64 = 12 * 1024 * 1024;
const HEADER:&str="time_ms,epoch,style,grips,gL,gR,activeL,activeR,hitL,hitR,speedL,speedR,nL,nR,leftX,leftY,leftZ,rightX,rightY,rightZ,pointsXYZ,deploy,tL,tR,blocked,castL,castR,strongL,strongR,ram,hp,weaponCharge,charged,slotted,fastFinisher,workspotFinisher,playerCharge,attacks,hits,damageEvents,lastDamage,travelLmm,travelRmm,taut,recovery,decisionId,family,lead,dirRight,dirForward,dirUp,launchMps,accelMps2,chordMm,sync,intensity,weights,roll,scissors,farLmm,coreLum,farRmm,coreRum";
struct Log {
    file: Option<BufWriter<std::fs::File>>,
    size: u64,
    last: Instant,
    flush: Instant,
    epoch: Option<f32>,
    mask: usize,
    decision: Option<u32>,
}
static LOG: Mutex<Option<Log>> = Mutex::new(None);

pub(super) fn sample(
    data: &[V4],
    counts: [usize; 2],
    active: [bool; 2],
    hits: [i32; 2],
    speed: [f64; 2],
    strong: [bool; 2],
    stats: impl FnOnce() -> String,
) {
    let Ok((cfg, decision)) = ACTIVE_CFG.try_lock().map(|g| *g) else {
        return;
    };
    // Fetch stats at 10 Hz or on contact, outside the file lock.
    static PROBE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    let mut fresh = None;
    if cfg.record {
        let due = PROBE.try_lock().is_ok_and(|v| {
            v.as_ref()
                .is_none_or(|(t, _)| t.elapsed().as_millis() >= 100 || hits != [0, 0])
        });
        if due {
            fresh = Some(stats());
        }
    }
    let Ok(mut guard) = LOG.try_lock() else {
        return;
    };
    if !cfg.record {
        *guard = None;
        if let Ok(mut last) = PROBE.try_lock() {
            *last = None;
        }
        return;
    }
    let now = Instant::now();
    let Ok(mut snapshot) = PROBE.try_lock() else {
        return;
    };
    if let Some(fields) = fresh {
        *snapshot = Some((now, fields));
    }
    let Some((_, fields)) = snapshot.as_ref() else {
        return;
    };
    let raw = RAW.load(Ordering::Acquire);
    let gate = cvr_rig::monowire::GATE.load(Ordering::Relaxed);
    let cast = [0usize, 1].map(|i| {
        cvr_rig::monowire::CASTING[i].load(Ordering::Acquire)
            && cfg.style != cvr_rig::monowire::Style::Original
            && counts[i] > 0
    });
    let edges = ((raw & 0x80808080) as usize) << 8
        | ((gate as usize) << 40)
        | (usize::from(cast[0]) << 2)
        | (usize::from(cast[1]) << 3)
        | (usize::from(active[0]) << 4)
        | (usize::from(active[1]) << 5);
    let log = guard.get_or_insert_with(|| Log {
        file: None,
        size: 0,
        last: now,
        flush: now,
        epoch: None,
        mask: 0,
        decision: None,
    });
    let mask = (usize::from(counts[0] > 0) + 2 * usize::from(counts[1] > 0)) | edges;
    if log.epoch == Some(data[0][3])
        || (mask == log.mask
            && log.decision == decision.map(|d| d.id)
            && hits == [0, 0]
            && log.last.elapsed().as_millis() < if mask & 3 == 0 { 100 } else { 22 })
    {
        return;
    }
    log.last = now;
    log.epoch = Some(data[0][3]);
    log.mask = mask;
    log.decision = decision.map(|d| d.id);
    if log.file.is_none() || log.size >= LIMIT {
        log.file = None;
        let path = cvr_host::paths::file(cvr_host::paths::Folder::Log, "monowire.csv");
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        if size >= LIMIT
            && std::fs::rename(&path, path.with_file_name("monowire-previous.csv")).is_err()
        {
            return;
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
        else {
            return;
        };
        let mut out = BufWriter::with_capacity(65536, file);
        log.size = if size >= LIMIT { 0 } else { size };
        if log.size == 0 {
            let _ = writeln!(out, "{HEADER}");
        }
        log.file = Some(out);
    }
    let Some(out) = log.file.as_mut() else { return };
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let g = raw & 65535;
    let mut row = format!(
        "{ms},{},{:?},{},{},{},{},{},{},{},{:.2},{:.2},{},{}",
        data[0][3],
        cfg.style,
        if cfg.both { "both" } else { "independent" },
        g & 255,
        g >> 8,
        active[0] as u8,
        active[1] as u8,
        hits[0],
        hits[1],
        speed[0],
        speed[1],
        counts[0],
        counts[1]
    );
    // Signed millimetres relative to body origin, in world axes. Skip quaternion rows.
    for (i, p) in data[2..4]
        .iter()
        .chain(data[6..6 + counts[0] + counts[1]].iter())
        .enumerate()
    {
        use std::fmt::Write as _;
        for k in 0..3 {
            let _ = write!(
                row,
                "{}{}",
                if i < 2 || (i == 2 && k == 0) {
                    ","
                } else {
                    " "
                },
                ((p[k] - data[1][k]) * 1000.).round() as i32
            );
        }
    }
    if mask & 3 == 0 {
        row.push(',');
    }
    row.push_str(&format!(
        ",{},{},{},{gate},{},{},{},{},{fields},{},{},{},{}",
        if cfg.triggers { "triggers" } else { "grips" },
        (raw >> 16) & 255,
        raw >> 24,
        cast[0] as u8,
        cast[1] as u8,
        strong[0] as u8,
        strong[1] as u8,
        cvr_rig::monowire::TRAVEL_MM[0].load(Ordering::Relaxed),
        cvr_rig::monowire::TRAVEL_MM[1].load(Ordering::Relaxed),
        cvr_rig::monowire::TAUT.load(Ordering::Acquire) as u8,
        if cfg.vanish { "vanish" } else { "return" }
    ));
    if let Some(d) = decision.filter(|d| d.id > 0) {
        use std::fmt::Write as _;
        let [x, y, z] = d.vector;
        let _ = write!(
            row,
            ",{},{},{},{x:.3},{y:.3},{z:.3},{:.3},{:.2},{:.0},{:.3},{:.3},",
            d.id,
            d.family,
            if d.lead == 0 { "L" } else { "R" },
            d.speed,
            d.acceleration,
            d.displacement * 1000.,
            d.sync,
            d.intensity
        );
        for (i, w) in d.weights.iter().enumerate() {
            if i > 0 {
                row.push(' ');
            }
            let _ = write!(row, "{w}");
        }
        let _ = write!(row, ",{}", d.roll);
    } else {
        row.push_str(",,,,,,,,,,,,,");
    }
    let [l, r] = [0usize, 1].map(|i| {
        if counts[i] > 0 {
            cvr_rig::monowire::CORE_SAMPLE[i].load(Ordering::Relaxed)
        } else {
            0
        }
    });
    row.push_str(&format!(
        ",{},{},{},{},{}\n",
        if cfg.centered { "lunge" } else { "sweep" },
        l >> 16,
        l & 65535,
        r >> 16,
        r & 65535
    ));
    log.size += row.len() as u64;
    let failed = out.write_all(row.as_bytes()).is_err()
        || if log.flush.elapsed().as_millis() >= 250 || mask & 3 == 0 || hits != [0, 0] {
            log.flush = now;
            out.flush().is_err()
        } else {
            false
        };
    if failed {
        log.file = None;
    }
}
