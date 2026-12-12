//! Interface translations.
//!
//! Every user-facing text is a variant of [`T`], with one translation per
//! language: forgetting a translation does not compile. Texts with values use
//! `{}` placeholders, filled in order by [`T::fill`].
//!
//! The language is global (read on every frame): detected from the system at
//! start-up, it can be changed from the toolbar.

use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Fr,
    En,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::Fr, Lang::En];

    /// Short code shown in the language selector.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Fr => "FR",
            Lang::En => "EN",
        }
    }

    /// The language of a locale such as `fr-FR` or `en_US.UTF-8`: French for
    /// any French locale, English otherwise.
    pub fn from_locale(locale: &str) -> Lang {
        if locale.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("fr")) {
            Lang::Fr
        } else {
            Lang::En
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    match LANG.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Fr,
    }
}

pub fn set_lang(lang: Lang) {
    LANG.store(lang as u8, Ordering::Relaxed);
}

/// Use the language of the system.
pub fn init_from_system() {
    if let Some(locale) = sys_locale::get_locale() {
        set_lang(Lang::from_locale(&locale));
    }
}

macro_rules! texts {
    ($($key:ident { fr: $fr:literal, en: $en:literal })*) => {
        /// A user-facing text (see the module documentation).
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum T {
            $($key,)*
        }

        impl T {
            #[cfg(test)]
            const ALL: &'static [T] = &[$(T::$key,)*];

            /// The text in a given language.
            pub fn in_lang(self, lang: Lang) -> &'static str {
                match (self, lang) {
                    $(
                        (T::$key, Lang::Fr) => $fr,
                        (T::$key, Lang::En) => $en,
                    )*
                }
            }
        }
    };
}

impl T {
    /// The text in the current language.
    pub fn get(self) -> &'static str {
        self.in_lang(lang())
    }

    /// The text with its `{}` placeholders replaced by `args`, in order.
    pub fn fill(self, args: &[&dyn Display]) -> String {
        fill(self.get(), args)
    }
}

impl Display for T {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.get())
    }
}

fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut args = args.iter();
    let mut parts = template.split("{}");
    if let Some(first) = parts.next() {
        out.push_str(first);
    }
    for part in parts {
        if let Some(arg) = args.next() {
            out.push_str(&arg.to_string());
        }
        out.push_str(part);
    }
    out
}

texts! {
    // Files
    OpenDialogTitle { fr: "Ouvrir un PDF", en: "Open a PDF" }
    SaveDialogTitle { fr: "Enregistrer le PDF", en: "Save the PDF" }
    PdfFilter { fr: "Documents PDF", en: "PDF documents" }
    CannotReadFile { fr: "Impossible de lire le fichier : {}", en: "Cannot read the file: {}" }
    UnreadablePdf { fr: "PDF illisible : {}", en: "Unreadable PDF: {}" }
    NoPages { fr: "Ce PDF ne contient aucune page.", en: "This PDF has no pages." }
    Saved { fr: "Enregistré : {}", en: "Saved: {}" }
    SaveFailed { fr: "Échec de l'enregistrement : {}", en: "Saving failed: {}" }
    RenderFailed { fr: "Rendu impossible : {}", en: "Cannot render: {}" }

    // Edits
    TextEdited { fr: "Texte modifié", en: "Text changed" }
    TextEditedSystemFont {
        fr: "Texte modifié avec la police {} installée sur votre système.",
        en: "Text changed using the font {} installed on your system."
    }
    TextEditedSubstituted {
        fr: "Police d'origine incomplète et introuvable sur le système : texte réécrit avec {} (police proche).",
        en: "The original font is incomplete and not installed: text rewritten with {} (a similar font)."
    }
    TextEditedStyled {
        fr: "Texte modifié (police {}).",
        en: "Text changed (font {})."
    }
    SharedElementEdited {
        fr: "Élément réutilisé : modifié partout où il apparaît.",
        en: "Reused element: changed everywhere it appears."
    }
    NoReplacementPossible { fr: "Aucun remplacement possible.", en: "No replacement was possible." }
    NoMatch { fr: "Aucune occurrence trouvée.", en: "No match found." }
    ReplacedCount { fr: "{} texte(s) modifié(s)", en: "{} text(s) changed" }
    ReplacedSubstituted {
        fr: ", dont {} avec une police proche (police d'origine introuvable)",
        en: ", {} of them with a similar font (original font not found)"
    }
    ReplacedErrors { fr: ", {} échec(s)", en: ", {} failure(s)" }
    UnsupportedEncoding {
        fr: "Ce texte utilise un encodage de police non pris en charge.",
        en: "This text uses an unsupported font encoding."
    }

    // Engine errors
    ErrUnreadableContent { fr: "Contenu de page illisible : {}", en: "Unreadable page content: {}" }
    ErrRunGone { fr: "Ce texte n'existe plus sur la page.", en: "This text is no longer on the page." }
    ErrCannotWriteContent { fr: "Impossible d'écrire le contenu : {}", en: "Cannot write the content: {}" }
    ErrPageNotFound { fr: "Page introuvable : {}", en: "Page not found: {}" }

    // Toolbar
    Open { fr: "Ouvrir", en: "Open" }
    Save { fr: "Enregistrer", en: "Save" }
    SaveAs { fr: "Enregistrer sous…", en: "Save as…" }
    ShortcutSaveAs { fr: "Ctrl+Maj+S", en: "Ctrl+Shift+S" }
    Undo { fr: "Annuler", en: "Undo" }
    Redo { fr: "Rétablir", en: "Redo" }
    ZoomOut { fr: "Zoom arrière", en: "Zoom out" }
    ZoomIn { fr: "Zoom avant", en: "Zoom in" }
    Fit { fr: "Ajuster", en: "Fit" }
    FitWidth { fr: "Ajuster à la largeur", en: "Fit to width" }
    TextBoxes { fr: "Zones de texte", en: "Text boxes" }
    TextBoxesHint {
        fr: "Afficher le contour de tous les textes modifiables",
        en: "Outline every editable text"
    }
    ToggleTheme { fr: "Changer de thème", en: "Switch theme" }
    Language { fr: "Langue", en: "Language" }

    // Status bar
    StatusEditing {
        fr: "Édition — Entrée pour valider, Échap pour annuler",
        en: "Editing — Enter to apply, Esc to cancel"
    }
    StatusClickToEdit { fr: "Cliquez sur un texte pour le modifier", en: "Click a text to edit it" }
    StatusNoDocument { fr: "Aucun document", en: "No document" }
    PageOf { fr: "Page {} / {}", en: "Page {} / {}" }
    TextBoxCount { fr: "{} zones de texte", en: "{} text boxes" }
    SharedElement {
        fr: "élément réutilisé",
        en: "reused element"
    }
    NotEditable { fr: "non modifiable", en: "not editable" }

    // Formatting bar
    Font { fr: "Police", en: "Font" }
    FontOriginal { fr: "Police d'origine ({})", en: "Original font ({})" }
    StandardFont { fr: "{} (standard)", en: "{} (standard)" }
    Bold { fr: "Gras", en: "Bold" }
    Italic { fr: "Italique", en: "Italic" }
    FontSize { fr: "Taille", en: "Size" }
    TextColor { fr: "Couleur du texte", en: "Text colour" }
    ApplyEdit { fr: "Valider (Entrée)", en: "Apply (Enter)" }
    CancelEdit { fr: "Annuler (Échap)", en: "Cancel (Esc)" }
    SharedElementHint {
        fr: "Élément réutilisé (en-tête, pied de page, logo…) : la modification s'appliquera partout où il apparaît.",
        en: "Reused element (header, footer, logo…): the change will apply everywhere it appears."
    }

    // Side panel
    TabPageTexts { fr: "Textes de la page", en: "Page texts" }
    TabSearch { fr: "Rechercher", en: "Search" }
    FilterHint { fr: "Filtrer…", en: "Filter…" }
    PageItems { fr: "Page {} — {} élément(s)", en: "Page {} — {} item(s)" }
    NoEditableText {
        fr: "Aucun texte modifiable sur cette page\n(page scannée ou texte vectorisé ?)",
        en: "No editable text on this page\n(scanned page or outlined text?)"
    }
    Find { fr: "Rechercher", en: "Find" }
    FindHint { fr: "texte à trouver", en: "text to find" }
    Replace { fr: "Remplacer", en: "Replace" }
    ReplaceHint { fr: "par…", en: "with…" }
    MatchCase { fr: "Respecter la casse", en: "Match case" }
    ReplaceAll { fr: "Tout remplacer", en: "Replace all" }
    TypeToSearch { fr: "Saisissez un texte pour lancer la recherche.", en: "Type a text to search for." }
    ResultCount { fr: "{} résultat(s)", en: "{} result(s)" }
    PageN { fr: "Page {}", en: "Page {}" }

    // Viewer
    DropPdfHere { fr: "Glissez un PDF ici", en: "Drop a PDF here" }
    OrClickToChoose { fr: "ou cliquez pour choisir un fichier", en: "or click to choose a file" }
    WelcomeShortcuts {
        fr: "Ctrl+O ouvrir · Ctrl+S enregistrer · Ctrl+F rechercher",
        en: "Ctrl+O open · Ctrl+S save · Ctrl+F find"
    }
    Rendering { fr: "Rendu en cours…", en: "Rendering…" }

    // Unsaved changes dialog
    UnsavedTitle { fr: "Modifications non enregistrées", en: "Unsaved changes" }
    UnsavedQuestion {
        fr: "Voulez-vous enregistrer les modifications apportées au document ?",
        en: "Do you want to save the changes made to the document?"
    }
    DontSave { fr: "Ne pas enregistrer", en: "Don't save" }
    Cancel { fr: "Annuler", en: "Cancel" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_placeholders_in_order() {
        assert_eq!(fill("Page {} / {}", &[&3, &10]), "Page 3 / 10");
        assert_eq!(fill("{} texte(s)", &[&"2"]), "2 texte(s)");
        assert_eq!(fill("sans valeur", &[&1]), "sans valeur");
        assert_eq!(fill("{} et {}", &[&1]), "1 et ");
    }

    #[test]
    fn locale_detection() {
        assert_eq!(Lang::from_locale("fr-FR"), Lang::Fr);
        assert_eq!(Lang::from_locale("FR_ca.UTF-8"), Lang::Fr);
        assert_eq!(Lang::from_locale("en-US"), Lang::En);
        assert_eq!(Lang::from_locale("de-DE"), Lang::En);
        assert_eq!(Lang::from_locale(""), Lang::En);
    }

    /// Every translation is filled in and takes as many values as the French text.
    #[test]
    fn translations_are_consistent() {
        for &t in T::ALL {
            let placeholders: Vec<usize> = Lang::ALL.iter().map(|&l| t.in_lang(l).matches("{}").count()).collect();
            for &l in &Lang::ALL {
                assert!(!t.in_lang(l).trim().is_empty(), "{t:?} is empty in {l:?}");
            }
            assert!(
                placeholders.windows(2).all(|w| w[0] == w[1]),
                "{t:?}: placeholder counts {placeholders:?}"
            );
        }
    }
}
