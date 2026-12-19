//! Finds images and videos for the gallery in messages

use twilight_model::channel::{Attachment, Message};

use crate::{
    gallery::{IMAGE_TYPES, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS},
    youtube::find_video_ids,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Image {
        source: String,
        filename: String,
        content_type: &'static str,
        url: String,
        size: u64,
    },
    Video {
        source: String,
        id: String,
    },
}

impl Item {
    /// Identifies the item on the homepage, so that nothing is added twice
    pub fn source(&self) -> &str {
        match self {
            Self::Image { source, .. } | Self::Video { source, .. } => source,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Image { filename, .. } => filename.clone(),
            Self::Video { id, .. } => format!("YouTube-Video {id}"),
        }
    }
}

fn supported_type(attachment: &Attachment) -> Option<&'static str> {
    let content_type = attachment.content_type.as_deref()?;
    let content_type = content_type.split(';').next()?.trim();
    IMAGE_TYPES
        .into_iter()
        .find(|supported| supported.eq_ignore_ascii_case(content_type))
}

/// Everything in a message which the gallery supports
pub fn find_items(message: &Message) -> Vec<Item> {
    let images = message.attachments.iter().filter_map(|attachment| {
        let pixels = attachment.width.unwrap_or(0) * attachment.height.unwrap_or(0);
        if attachment.size > MAX_IMAGE_BYTES || pixels > MAX_IMAGE_PIXELS {
            return None;
        }
        Some(Item::Image {
            source: format!("discord:{}", attachment.id),
            filename: attachment.filename.clone(),
            content_type: supported_type(attachment)?,
            url: attachment.url.clone(),
            size: attachment.size,
        })
    });
    let videos = find_video_ids(&message.content)
        .into_iter()
        .map(|id| Item::Video {
            source: format!("discord:{}:{id}", message.id),
            id,
        });
    images.chain(videos).collect()
}
