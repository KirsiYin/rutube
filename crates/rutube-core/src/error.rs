use thiserror::Error;

pub type Result<T> = std::result::Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid YouTube video ID: {0}")]
    InvalidVideoId(String),

    #[error("invalid YouTube channel ID: {0}")]
    InvalidChannelId(String),

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("stream extraction error: {0}")]
    Extractor(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("media player error: {0}")]
    Player(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_every_core_error_variant() {
        assert_eq!(
            CoreError::InvalidVideoId("bad".to_owned()).to_string(),
            "invalid YouTube video ID: bad"
        );
        assert_eq!(
            CoreError::InvalidChannelId(String::new()).to_string(),
            "invalid YouTube channel ID: "
        );
        assert_eq!(
            CoreError::InvalidUrl("ht!tp".to_owned()).to_string(),
            "invalid URL: ht!tp"
        );
        assert_eq!(
            CoreError::Network("timeout".to_owned()).to_string(),
            "network error: timeout"
        );
        assert_eq!(
            CoreError::Extractor("missing yt-dlp".to_owned()).to_string(),
            "stream extraction error: missing yt-dlp"
        );
        assert_eq!(
            CoreError::Storage("locked".to_owned()).to_string(),
            "storage error: locked"
        );
        assert_eq!(
            CoreError::Player("mpv init failed".to_owned()).to_string(),
            "media player error: mpv init failed"
        );
        assert_eq!(
            CoreError::NotFound("channel".to_owned()).to_string(),
            "not found: channel"
        );

        let io_err = CoreError::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "file missing",
        ));
        assert!(io_err.to_string().contains("io error:"));
        assert!(io_err.to_string().contains("file missing"));
    }
}
