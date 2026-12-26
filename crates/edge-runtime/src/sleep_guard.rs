use std::process::{Child, Command, Stdio};

/// 跨平台防系统休眠锁（macOS 使用系统原生 `caffeinate -i -w <pid>`，进程退出自动释放）。
#[derive(Default)]
pub struct SleepInhibitor {
    active: bool,
    #[cfg(target_os = "macos")]
    child: Option<Child>,
}

impl SleepInhibitor {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if enabled == self.active {
            return self.active;
        }
        if enabled {
            #[cfg(target_os = "macos")]
            {
                let pid = std::process::id().to_string();
                match Command::new("/usr/bin/caffeinate")
                    .args(["-i", "-w", &pid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(child) => {
                        self.child = Some(child);
                        self.active = true;
                    }
                    Err(_) => {
                        self.active = false;
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.active = true;
            }
        } else {
            self.release();
        }
        self.active
    }

    fn release(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.active = false;
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}
