//! deb 包元信息 + 纯 Rust ELF GLIBC 符号版本诊断（解析 .gnu.version_r / DT_VERNEED）
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElfDiagnosis {
    pub file: String,
    pub arch: String,
    pub required_glibc: Vec<String>,
    pub system_glibc: String,
    pub max_required: String,
    pub compatible: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebInfo {
    pub file: String,
    pub members: Vec<String>,
    pub control: String,
}

/// 解析 ar 归档（.deb）成员名与 control 段
pub fn inspect_deb(path: &Path) -> Result<DebInfo, String> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    if data.len() < 8 || &data[..8] != b"!<arch>\n" {
        return Err("不是有效的 ar/.deb 归档".into());
    }
    let mut members = Vec::new();
    let mut control = String::new();
    let mut pos = 8usize;
    while pos + 60 <= data.len() {
        let hdr = &data[pos..pos + 60];
        let name = String::from_utf8_lossy(&hdr[0..16]).trim().trim_end_matches('/').to_string();
        let size: usize = String::from_utf8_lossy(&hdr[48..58]).trim().parse().unwrap_or(0);
        let body_start = pos + 60;
        let body_end = body_start.saturating_add(size).min(data.len());
        members.push(name.clone());
        if name.starts_with("control") {
            control = String::from_utf8_lossy(&data[body_start..body_end]).chars().take(600).collect();
        }
        let next = body_end + (size % 2);
        // 防护：size 解析失败(=0)或头部异常时强制前进，避免死循环
        if next <= pos { break; }
        pos = next;
    }
    Ok(DebInfo { file: path.display().to_string(), members, control })
}

/// 判断是否为 ELF 文件
pub fn is_elf(path: &Path) -> bool {
    fs::File::open(path)
        .and_then(|mut f| {
            use std::io::Read;
            let mut b = [0u8; 4];
            f.read_exact(&mut b)?;
            Ok(&b == b"\x7fELF")
        })
        .unwrap_or(false)
}

fn read_u16(b: &[u8], o: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) }
fn read_u32(b: &[u8], o: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) }
fn read_u64(b: &[u8], o: usize) -> Option<u64> { Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?)) }

/// 将虚拟地址映射到文件偏移（基于 PT_LOAD）
fn vaddr_to_offset(data: &[u8], phoff: u64, phentsize: u16, phnum: u16, vaddr: u64) -> Option<usize> {
    for i in 0..phnum as usize {
        let off = phoff as usize + i * phentsize as usize;
        let p_type = read_u32(data, off)?;
        if p_type != 1 { continue; } // PT_LOAD
        let p_offset = read_u64(data, off + 8)?;
        let p_vaddr = read_u64(data, off + 16)?;
        let p_filesz = read_u64(data, off + 32)?;
        if vaddr >= p_vaddr && vaddr < p_vaddr + p_filesz {
            return Some((p_offset + (vaddr - p_vaddr)) as usize);
        }
    }
    None
}

fn cstr_at(data: &[u8], offset: usize) -> String {
    if offset >= data.len() { return String::new(); }
    let end = data[offset..].iter().position(|&b| b == 0).map(|p| offset + p).unwrap_or(data.len());
    String::from_utf8_lossy(&data[offset..end]).to_string()
}

/// 纯 Rust 解析 ELF64 DT_VERNEED，返回所需的 GLIBC_x.y 版本列表
pub fn diagnose_elf(path: &Path, system_glibc: &str) -> Result<ElfDiagnosis, String> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    if data.len() < 64 || &data[..4] != b"\x7fELF" { return Err("不是 ELF 文件".into()); }
    if data[4] != 2 { return Err("暂仅支持 ELF64（x86_64/aarch64/loongarch64）".into()); }

    let machine = read_u16(&data, 18).unwrap_or(0);
    let arch = match machine {
        62 => "x86_64", 183 => "aarch64", 258 => "loongarch64", _ => "unknown",
    }.to_string();

    let phoff = read_u64(&data, 32).unwrap_or(0);
    let phentsize = read_u16(&data, 54).unwrap_or(0);
    let phnum = read_u16(&data, 56).unwrap_or(0);

    let mut dt_strtab = None;
    let mut dt_strsz = None;
    let mut dt_verneed = None;
    let mut dt_verneednum = None;

    for i in 0..phnum as usize {
        let off = phoff as usize + i * phentsize as usize;
        if read_u32(&data, off).unwrap_or(0) != 2 { continue; } // PT_DYNAMIC
        let dyn_off = read_u64(&data, off + 8).unwrap_or(0) as usize;
        let dyn_sz = read_u64(&data, off + 32).unwrap_or(0) as usize;
        let mut p = dyn_off;
        while p + 16 <= dyn_off + dyn_sz && p + 16 <= data.len() {
            let tag = read_u64(&data, p).unwrap_or(0);
            let val = read_u64(&data, p + 8).unwrap_or(0);
            match tag {
                5 => dt_strtab = Some(val),
                10 => dt_strsz = Some(val),
                0x6ffffffe => dt_verneed = Some(val),
                0x6fffffff => dt_verneednum = Some(val),
                0 => break,
                _ => {}
            }
            p += 16;
        }
    }

    let (Some(vn_vaddr), Some(vn_num), Some(str_vaddr)) = (dt_verneed, dt_verneednum, dt_strtab) else {
        return Ok(ElfDiagnosis {
            file: path.display().to_string(), arch, required_glibc: vec![],
            system_glibc: system_glibc.into(), max_required: "-".into(), compatible: true,
            note: "静态链接或无动态版本需求".into(),
        });
    };

    let str_off = vaddr_to_offset(&data, phoff, phentsize, phnum, str_vaddr).unwrap_or(0);
    let strsz = dt_strsz.unwrap_or(0) as usize;
    let strdata = &data[str_off.min(data.len())..(str_off + strsz).min(data.len())];
    let mut vn_off = vaddr_to_offset(&data, phoff, phentsize, phnum, vn_vaddr).unwrap_or(0);

    let mut required = Vec::new();
    for _ in 0..vn_num.min(256) {
        if vn_off + 16 > data.len() { break; }
        let vn_cnt = read_u16(&data, vn_off + 2).unwrap_or(0);
        let vn_file = read_u32(&data, vn_off + 4).unwrap_or(0) as usize;
        let vn_aux = read_u32(&data, vn_off + 8).unwrap_or(0) as usize;
        let vn_next = read_u32(&data, vn_off + 12).unwrap_or(0) as usize;
        let lib = cstr_at(strdata, vn_file);
        let mut aux_off = vn_off + vn_aux;
        for _ in 0..vn_cnt.min(256) {
            if aux_off + 16 > data.len() { break; }
            let vna_name = read_u32(&data, aux_off + 8).unwrap_or(0) as usize;
            let vna_next = read_u32(&data, aux_off + 12).unwrap_or(0) as usize;
            let ver = cstr_at(strdata, vna_name);
            if lib == "libc.so.6" && ver.starts_with("GLIBC_") && !required.contains(&ver) {
                required.push(ver);
            }
            if vna_next == 0 { break; }
            aux_off += vna_next;
        }
        if vn_next == 0 { break; }
        vn_off += vn_next;
    }

    required.sort_by(|a, b| version_cmp(a, b));
    let max_required = required.last().cloned().unwrap_or_else(|| "-".into());
    let compatible = required.iter().all(|v| version_le(v, system_glibc));
    let note = if compatible {
        "ELF 所需 GLIBC 版本均不超过当前系统".into()
    } else {
        "检测到高于系统 glibc 的符号需求，建议匹配源版本/降级或隔离运行，严禁替换系统 libc6".into()
    };
    Ok(ElfDiagnosis {
        file: path.display().to_string(), arch, required_glibc: required,
        system_glibc: system_glibc.into(), max_required, compatible, note,
    })
}

fn parse_ver(v: &str) -> (u32, u32) {
    let rest = v.trim_start_matches("GLIBC_");
    let mut it = rest.split('.');
    let maj = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (maj, min)
}
fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering { parse_ver(a).cmp(&parse_ver(b)) }
fn version_le(a: &str, b: &str) -> bool { parse_ver(a) <= parse_ver(b) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 版本比较_数值而非字典序() {
        assert_eq!(parse_ver("GLIBC_2.17"), (2, 17));
        assert!(version_le("GLIBC_2.9", "GLIBC_2.17"));
        assert!(!version_le("GLIBC_2.34", "GLIBC_2.31"));
        assert!(version_le("GLIBC_2.31", "GLIBC_2.31"));
        assert_eq!(version_cmp("GLIBC_2.28", "GLIBC_2.31"), std::cmp::Ordering::Less);
        assert_eq!(version_cmp("GLIBC_2.4", "GLIBC_2.17"), std::cmp::Ordering::Less);
    }

    #[test]
    fn is_elf_魔数识别() {
        let p = std::env::temp_dir().join("kc_test_elf.bin");
        fs::write(&p, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert!(is_elf(&p));
        fs::write(&p, b"not an elf").unwrap();
        assert!(!is_elf(&p));
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn diagnose_elf_真实系统二进制() {
        let d = diagnose_elf(Path::new("/bin/ls"), "2.31").expect("应能诊断 /bin/ls");
        assert_eq!(d.arch, "aarch64");
        assert!(!d.required_glibc.is_empty());
        assert!(d.compatible);
        assert!(d.max_required.starts_with("GLIBC_"));
        // 拒绝非 ELF
        assert!(diagnose_elf(Path::new("/etc/fstab"), "2.31").is_err());
    }

    #[test]
    fn inspect_deb_损坏归档不死循环() {
        let p = std::env::temp_dir().join("kc_test_broken.deb");
        // 合法魔数 + 一个 size 字段全空格的坏头（size=0）
        let mut data = b"!<arch>\n".to_vec();
        data.extend_from_slice(&[b' '; 60]);
        fs::write(&p, &data).unwrap();
        let d = inspect_deb(&p).expect("坏归档应安全返回而非死循环");
        assert!(d.members.len() <= 1);
        fs::remove_file(&p).unwrap();
    }
}
