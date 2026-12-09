//! The media types that a file's extension stands for, to compare a file with the formats that a
//! DMP plans for a dataset.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the jev-files step uses them, which comes next")
)]

/// The media types of each extension, which a DMP's `distribution[].format` may name. An
/// extension can stand for more than one, as `.wav` does.
const MEDIA_TYPES: &[(&str, &[&str])] = &[
    ("csv", &["text/csv"]),
    ("tsv", &["text/tab-separated-values"]),
    ("txt", &["text/plain"]),
    ("json", &["application/json"]),
    ("geojson", &["application/geo+json", "application/json"]),
    ("xml", &["application/xml", "text/xml"]),
    (
        "xlsx",
        &["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
    ),
    ("xls", &["application/vnd.ms-excel"]),
    (
        "docx",
        &["application/vnd.openxmlformats-officedocument.wordprocessingml.document"],
    ),
    ("odt", &["application/vnd.oasis.opendocument.text"]),
    ("ods", &["application/vnd.oasis.opendocument.spreadsheet"]),
    ("pdf", &["application/pdf"]),
    ("sav", &["application/x-spss-sav"]),
    ("dta", &["application/x-stata-dta"]),
    ("xpt", &["application/x-sas-xport"]),
    ("nc", &["application/x-netcdf", "application/netcdf"]),
    ("tif", &["image/tiff"]),
    ("tiff", &["image/tiff"]),
    ("jpg", &["image/jpeg"]),
    ("jpeg", &["image/jpeg"]),
    ("png", &["image/png"]),
    ("svg", &["image/svg+xml"]),
    ("mp3", &["audio/mpeg"]),
    ("m4a", &["audio/mp4"]),
    ("wav", &["audio/wav", "audio/x-wav"]),
    ("mp4", &["video/mp4"]),
    ("avi", &["video/x-msvideo"]),
    ("zip", &["application/zip"]),
    ("gz", &["application/gzip"]),
    ("fastq", &["text/x-fastq"]),
    ("fq", &["text/x-fastq"]),
    ("parquet", &["application/vnd.apache.parquet"]),
];

/// The media types of a file with the lower-case `extension`, its last one. An extension the
/// table lacks, or none, stands for `text/plain` when the file is text and
/// `application/octet-stream` when it is binary.
pub(super) fn media_types(extension: Option<&str>, binary: bool) -> Vec<String> {
    let known = MEDIA_TYPES
        .iter()
        .find(|(known, _)| Some(*known) == extension)
        .map(|(_, types)| *types);
    let types = match known {
        Some(types) => types,
        None if binary => &["application/octet-stream"],
        None => &["text/plain"],
    };
    types
        .iter()
        .map(|media_type| media_type.to_string())
        .collect()
}

/// Whether `entry` of a DMP's `format`, such as `text/csv` or `.csv`, names a file with the
/// lower-case `extension` and `media_types`. The entry counts without regard to case, spaces
/// around it, parameters after `;` and a leading dot.
pub(super) fn matches(entry: &str, extension: Option<&str>, media_types: &[String]) -> bool {
    let entry = entry.split(';').next().unwrap_or_default().trim();
    let entry = entry.strip_prefix('.').unwrap_or(entry).to_lowercase();
    Some(entry.as_str()) == extension || media_types.contains(&entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_a_format_by_media_type_or_extension_however_the_plan_writes_it() {
        let csv = media_types(Some("csv"), false);
        let gz = media_types(Some("gz"), true);
        let dat = media_types(Some("dat"), false);
        let bin = media_types(None, true);
        let found = |entry: &str, extension: Option<&str>, types: &[String]| {
            matches(entry, extension, types)
        };

        assert_eq!(
            [
                found("text/csv", Some("csv"), &csv),
                found(" Text/CSV; charset=utf-8", Some("csv"), &csv),
                found(".CSV", Some("csv"), &csv),
                found("csv", Some("csv"), &csv),
                found("application/json", Some("csv"), &csv),
                // Only the last extension counts, so `data.csv.gz` is a gzip file.
                found("application/gzip", Some("gz"), &gz),
                found("text/csv", Some("gz"), &gz),
                found("text/plain", Some("dat"), &dat),
                found("application/octet-stream", None, &bin),
                found("text/plain", None, &bin),
            ],
            [
                true, true, true, true, false, true, false, true, true, false
            ]
        );
    }
}
