//! Prints what the drive scanner sees on this machine (compare with the C# app's Drives page).
fn main() {
    let snapshot = dm_core::drives::scanner::scan(60, &Default::default());
    for disk in &snapshot.disks {
        println!(
            "Disk {} {:?} bus={:?} media={:?} size={} health={:?} temp={:?} life={:?} poh={:?} notes={:?} letters={}",
            disk.number,
            disk.model,
            disk.bus,
            disk.media,
            disk.size_bytes,
            disk.health,
            disk.temperature_c,
            disk.life_remaining_percent,
            disk.power_on_hours,
            disk.health_notes,
            disk.volume_letters()
        );
    }
    for v in &snapshot.volumes {
        println!(
            "{} {:?} {} total={} free={} disks={:?} nt={} sys={}",
            v.letter, v.label, v.file_system, v.total_bytes, v.free_bytes, v.disk_numbers, v.nt_device, v.is_system
        );
    }
}
