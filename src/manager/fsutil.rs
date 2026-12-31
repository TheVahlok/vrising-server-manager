use super::{MANAGED_MARKER, MARKER_FORMAT, Result, display_path, invalid, write_json};
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(crate) fn has_staging_component(path: &Path) -> bool {
    // Check resolved existing-ancestor components (case-insensitive) plus missing tail components.
    comparable_components(path).into_iter().any(|part| {
        let lower = part.to_ascii_lowercase();
        lower.starts_with(".vrmanager-delete-")
            || lower.starts_with(".vrmanager-move-")
            || lower == "staging-delete"
    })
}

pub(crate) fn clean_canonical(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(display_path(&fs::canonicalize(path)?)))
}

pub(crate) fn write_managed_marker(root: &Path, id: u64) -> Result<()> {
    write_json(
        &root.join(MANAGED_MARKER),
        &json!({
            "format": MARKER_FORMAT,
            "instanceId": id,
            "version": 1,
        }),
    )
}

pub(crate) fn relative_path_inside(child: &Path, parent: &Path) -> Option<PathBuf> {
    let c = fs::canonicalize(child).unwrap_or_else(|_| child.to_path_buf());
    let p = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let pc: Vec<_> = p.components().collect();
    let cc: Vec<_> = c.components().collect();
    if cc.len() < pc.len() {
        return None;
    }
    if !pc.iter().zip(&cc).all(|(a, b)| {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }) {
        return None;
    }
    let mut rel = PathBuf::new();
    for part in &cc[pc.len()..] {
        rel.push(part.as_os_str());
    }
    Some(rel)
}

pub(crate) fn tree_entries(root: &Path) -> Result<(BTreeSet<PathBuf>, BTreeSet<PathBuf>)> {
    fn visit(
        root: &Path,
        current: &Path,
        dirs: &mut BTreeSet<PathBuf>,
        files: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0 {
                return Err(invalid(
                    "La instalación contiene un enlace/junction y no se copia automáticamente a otra unidad; usá la misma unidad o quitá el enlace.",
                ));
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| invalid("No se pudo calcular ruta relativa para verificación."))?
                .to_path_buf();
            if meta.is_dir() {
                dirs.insert(relative);
                visit(root, &path, dirs, files)?;
            } else if meta.is_file() {
                files.insert(relative);
            } else {
                return Err(invalid("Tipo de archivo no verificable en la copia.").into());
            }
        }
        Ok(())
    }
    let mut dirs = BTreeSet::new();
    let mut files = BTreeSet::new();
    visit(root, root, &mut dirs, &mut files)?;
    Ok((dirs, files))
}

pub(crate) fn files_identical(a: &Path, b: &Path) -> Result<bool> {
    let mut fa = fs::File::open(a)?;
    let mut fb = fs::File::open(b)?;
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let ra = fa.read(&mut ba)?;
        let rb = fb.read(&mut bb)?;
        if ra != rb || ba[..ra] != bb[..rb] {
            return Ok(false);
        }
        if ra == 0 {
            return Ok(true);
        }
    }
}

pub(crate) fn verify_tree_identical(source: &Path, target: &Path) -> Result<()> {
    reparse_free_dir(source, true)?;
    reparse_free_dir(target, true)?;
    let (src_dirs, mut src_files) = tree_entries(source)?;
    let (dst_dirs, mut dst_files) = tree_entries(target)?;
    // Root ownership marker may be written on destination only (legacy origins lack it); its
    // contents and destination placement are written and checked by us separately.
    src_files.remove(Path::new(MANAGED_MARKER));
    dst_files.remove(Path::new(MANAGED_MARKER));
    if src_dirs != dst_dirs || src_files != dst_files {
        return Err(invalid(
            "La copia no contiene exactamente las mismas carpetas y archivos que el origen.",
        )
        .into());
    }
    for relative in &src_files {
        if !files_identical(&source.join(relative), &target.join(relative))? {
            return Err(invalid(format!(
                "El contenido de {} no coincide con la copia; no se toca el origen.",
                relative.display()
            ))
            .into());
        }
    }
    Ok(())
}

pub(crate) fn remove_verified_child_folder(
    base: &Path,
    target: &Path,
    expected_name: &str,
    name_prefix: &str,
) -> Result<()> {
    if target.parent() != Some(base)
        || target.file_name().and_then(|name| name.to_str()) != Some(expected_name)
        || !expected_name.starts_with(name_prefix)
        || !target.starts_with(base)
    {
        return Err(invalid(
            "La ruta de limpieza no coincide exactamente con la carpeta temporal verificada.",
        ));
    }
    reparse_free_dir(target, false)?;
    match fs::remove_dir_all(target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn comparable_components(path: &Path) -> Vec<String> {
    // Canonicalize the nearest existing ancestor and append missing tail components so a
    // non-existing destination (C:\...) and an existing origin (\\?\C:\...) share one prefix form.
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(canonical) = fs::canonicalize(&current) {
            let mut full = PathBuf::from(display_path(&canonical));
            for part in missing.iter().rev() {
                full.push(part);
            }
            return full
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
        }
        match current.file_name() {
            Some(name) => {
                missing.push(name.to_os_string());
                if !current.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    PathBuf::from(display_path(path))
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect()
}

pub(crate) fn is_component_prefix(small: &[String], large: &[String]) -> bool {
    small.len() <= large.len()
        && small
            .iter()
            .zip(large)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

pub(crate) fn components_overlap(a: &[String], b: &[String]) -> bool {
    is_component_prefix(a, b) || is_component_prefix(b, a)
}

pub(crate) fn reparse_free_dir(path: &Path, required: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0 {
                return Err(invalid(format!(
                    "{} es un vínculo o junction; por seguridad no se opera sobre vínculos.",
                    display_path(path)
                )));
            }
            if required && !meta.is_dir() {
                return Err(invalid(format!(
                    "La ruta {} no es una carpeta válida.",
                    display_path(path)
                )));
            }
            Ok(())
        }
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
