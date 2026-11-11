use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Unset until `init_audit_log`: events are then dropped (e.g. in tests).
static AUDIT_LOG: Mutex<Option<File>> = Mutex::new(None);

/// Append audit events to `path` from now on. The server points this into its data directory.
pub fn init_audit_log(path: &Path) -> std::io::Result<()>
{
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    *AUDIT_LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    Ok(())
}

/// Security audit event
pub struct AuditEvent 
{
    pub key_id: String,
    pub action: String,
    pub ip: String,
    pub success: bool,
}

/// Write immutable audit log
pub fn write_audit(event: AuditEvent) 
{
    let mut file = match AUDIT_LOG.lock() 
    {
        Ok(file) => file,
        Err(err) => {
            eprintln!("failed to lock audit log: {}", err);
            return;
        }
    };

    let Some(file) = file.as_mut() else 
    {
        return;
    };

    let timestamp = now_ns();

    let line = format!(
        "{}|{}|{}|{}|{}\n",
        timestamp, event.key_id, event.action, event.ip, event.success
    );

    if let Err(err) = file.write_all(line.as_bytes()) 
    {
        eprintln!("failed to write audit log: {}", err);
    }
}

fn now_ns() -> i64 
{
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64
}
