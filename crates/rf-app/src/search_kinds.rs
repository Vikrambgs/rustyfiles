//! `kind:video` in a search text, as Explorer has it (asked for on Discord: "search by kind like Explorer's art:=video").
//!
//! Windows' own search understands it only inside folders its index covers, and only with the keywords of the system's language.
//! Here a kind word is turned into the list of that kind's extensions (`ext:mp4,mov,…`, see `rf_core::namefilter`), which the
//! filter of the open folder, our name index and the walk of the disk all understand: it works in every folder. The keyword and the
//! kind are known in English and in a handful of other languages (Windows' own localized keywords among them: German `art:`,
//! Turkish `tür:`), with or without the `=` Windows writes after the colon.

use std::sync::OnceLock;

use crate::icons::{Category, KNOWN_EXTS, category_for_ext};

/// Extensions treated as 3D models (the icon categories do not separate them from text).
pub(crate) const MODEL_EXTS: &[&str] = &[
    "glb", "gltf", "fbx", "obj", "stl", "ply", "step", "stp", "iges", "igs", "brep", "dae", "3ds", "3mf", "off", "usd", "usda", "usdc", "usdz", "abc", "wrl",
    "vrml", "blend", "drc", "splat", "spz",
];

/// "kind" in the languages we know it in (lower case, as `fold` leaves them).
#[cfg(test)]
const KEYS: [&str; 14] = ["kind", "type", "tür", "tur", "art", "typ", "tipo", "clase", "genre", "soort", "rodzaj", "вид", "тип", "نوع"];

/// Maps a localized or synonym kind word to its canonical key used in `rf_core::query`.
pub(crate) fn canonical_kind(word: &str) -> Option<&'static str> {
    match word {
        "picture" | "pictures" | "image" | "images" | "photo" | "photos" | "pic" | "pics" | "resim" | "resimler" | "fotoğraf" | "fotograf"
        | "görüntü" | "görsel" | "bild" | "bilder" | "foto" | "fotos" | "imagen" | "imagem" | "immagine" | "afbeelding" | "obraz"
        | "изображение" | "фото" | "صورة" | "صور" => Some("image"),
        "video" | "videos" | "movie" | "movies" | "film" | "filme" | "vídeo" | "видео" | "wideo" | "فيديو" | "أفلام" | "افلام" => Some("video"),
        "music" | "audio" | "song" | "songs" | "sound" | "müzik" | "muzik" | "ses" | "şarkı" | "musik" | "música" | "musica" | "musique"
        | "muziek" | "muzyka" | "музыка" | "صوت" | "صوتيات" | "موسيقى" => Some("audio"),
        "model" | "models" | "3d" | "3b" | "mesh" | "meshes" | "modell" | "modelle" | "modelo" | "modelos" | "modèle" | "modèles" => Some("model"),
        "document" | "documents" | "doc" | "docs" | "belge" | "belgeler" | "doküman" | "dokument" | "dokumente" | "documento"
        | "documentos" | "документ" | "مستند" | "مستندات" | "وثيقة" | "وثائق" => Some("document"),
        "archive" | "archives" | "zip" | "compressed" | "arşiv" | "arsiv" | "archiv" | "archivo" | "arquivo" | "архив"
        | "أرشيف" | "ارشيف" | "مضغوط" => Some("archive"),
        "program" | "programs" | "app" | "apps" | "exe" | "uygulama" | "programm" | "programme" | "programa" | "программа"
        | "تطبيق" | "تطبيقات" | "برنامج" | "برامج" => Some("program"),
        "code" | "kod" | "código" | "codigo" | "код" | "كود" | "برمجة" | "شفرة" => Some("code"),
        "text" | "txt" | "metin" | "texto" | "texte" | "текст" | "نص" | "نصوص" => Some("text"),
        "spreadsheet" | "spreadsheets" | "sheet" | "table" | "tablo" | "tabelle" | "جدول" | "جداول" => Some("spreadsheet"),
        "pdf" => Some("pdf"),
        _ => None,
    }
}

/// Returns the static extension list for a canonical kind name (e.g. `"image"`, `"model"`).
pub(crate) fn exts_for_kind(canon: &str) -> Option<&'static [&'static str]> {
    use Category::*;
    fn cached(slot: &'static OnceLock<Vec<&'static str>>, cats: &'static [Category], exclude_models: bool) -> &'static [&'static str] {
        slot.get_or_init(|| {
            KNOWN_EXTS
                .iter()
                .copied()
                .filter(|e| cats.contains(&category_for_ext(e)) && (!exclude_models || !MODEL_EXTS.contains(e)))
                .collect()
        })
        .as_slice()
    }
    static IMAGE: OnceLock<Vec<&'static str>> = OnceLock::new();
    static VIDEO: OnceLock<Vec<&'static str>> = OnceLock::new();
    static AUDIO: OnceLock<Vec<&'static str>> = OnceLock::new();
    static DOCUMENT: OnceLock<Vec<&'static str>> = OnceLock::new();
    static ARCHIVE: OnceLock<Vec<&'static str>> = OnceLock::new();
    static PROGRAM: OnceLock<Vec<&'static str>> = OnceLock::new();
    static CODE: OnceLock<Vec<&'static str>> = OnceLock::new();
    static TEXT: OnceLock<Vec<&'static str>> = OnceLock::new();
    static SHEET: OnceLock<Vec<&'static str>> = OnceLock::new();
    static PDF: OnceLock<Vec<&'static str>> = OnceLock::new();
    match canon {
        "model" => Some(MODEL_EXTS),
        "image" => Some(cached(&IMAGE, &[Image], true)),
        "video" => Some(cached(&VIDEO, &[Video], false)),
        "audio" => Some(cached(&AUDIO, &[Audio], false)),
        "document" => Some(cached(&DOCUMENT, &[Document, Spreadsheet, Pdf, Text], true)),
        "archive" => Some(cached(&ARCHIVE, &[Archive], false)),
        "program" => Some(cached(&PROGRAM, &[Executable], false)),
        "code" => Some(cached(&CODE, &[Code], false)),
        "text" => Some(cached(&TEXT, &[Text], true)),
        "spreadsheet" => Some(cached(&SHEET, &[Spreadsheet], false)),
        "pdf" => Some(cached(&PDF, &[Pdf], false)),
        _ => None,
    }
}

/// `key:value` or `key:=value` with a key of [`KEYS`] and a value that names a kind: its extensions.
#[cfg(test)]
fn kind_word(word: &str) -> Option<&'static [&'static str]> {
    let (key, value) = word.split_once(':')?;
    let key = key.to_lowercase();
    if !KEYS.contains(&key.as_str()) {
        return None;
    }
    let value = value.trim_start_matches('=').to_lowercase();
    exts_for_kind(canonical_kind(&value)?)
}

/// `text` with each kind word replaced by the `ext:` list of that kind. A text with none comes back as it is (no copy made of its
/// words); a kind we do not know stays a word of the name, as before.
#[cfg(test)]
pub fn expand(text: &str) -> String {
    if !text.contains(':') || !text.split_whitespace().any(|w| kind_word(w).is_some()) {
        return text.to_string();
    }
    text.split_whitespace().map(|w| kind_word(w).map_or_else(|| w.to_string(), |exts| format!("ext:{}", exts.join(",")))).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_becomes_its_extensions() {
        let f = rf_core::namefilter::parse(&expand("kind:video tatil"));
        assert_eq!(f.name, "tatil");
        assert!(f.ext_ok("a.MP4") && f.ext_ok("b.mkv") && !f.ext_ok("c.jpg") && !f.ext_ok("d.pdf"));
        // Windows' own spellings: with "=", in German and in Turkish
        for q in ["art:=video", "tür:video", "Kind:=Videos", "TYPE:film"] {
            let f = rf_core::namefilter::parse(&expand(q));
            assert!(f.name.is_empty() && f.ext_ok("x.mov") && !f.ext_ok("x.png"), "{q}");
        }
        let docs = rf_core::namefilter::parse(&expand("kind:document"));
        assert!(docs.ext_ok("a.docx") && docs.ext_ok("a.pdf") && docs.ext_ok("a.xlsx") && docs.ext_ok("a.txt") && !docs.ext_ok("a.mp3"));
        let pics = rf_core::namefilter::parse(&expand("tür:resim"));
        assert!(pics.ext_ok("a.jpg") && pics.ext_ok("a.heic") && pics.ext_ok("a.HIF") && pics.ext_ok("a.hif") && !pics.ext_ok("a.mp4"));
    }

    #[test]
    fn kind_model_matches_the_filter_panels_3d_extensions() {
        let models = rf_core::namefilter::parse(&expand("kind:model"));
        assert!(models.ext_ok("scene.glb") && models.ext_ok("part.STEP") && models.ext_ok("mesh.fbx"));
        assert!(!models.ext_ok("notes.txt") && !models.ext_ok("photo.png"));
        assert_eq!(canonical_kind("3d"), Some("model"));
        assert_eq!(canonical_kind("3b"), Some("model"));
        assert_eq!(exts_for_kind("model"), Some(MODEL_EXTS));
    }

    #[test]
    fn other_texts_stay_as_they_are() {
        for q in ["", "rapor", "C:\\a b", "kind:", "kind:nothing-we-know", "note: video", "tag:video", "ext:pdf", "*.mp4"] {
            assert_eq!(expand(q), q, "{q}");
        }
    }

    #[test]
    fn every_kind_has_extensions_and_every_listed_extension_a_kind() {
        use Category::*;
        for k in [Image, Video, Audio, Archive, Code, Document, Spreadsheet, Pdf, Executable, Text] {
            assert!(KNOWN_EXTS.iter().any(|e| category_for_ext(e) == k), "{k:?}");
        }
        for e in KNOWN_EXTS {
            assert_ne!(category_for_ext(e), Other, "{e} is listed but has no kind");
        }
    }
}
