//! Discord's message components: replies with sections that open, and reading such messages back as the
//! text imp writes.

use serde_json::{Value, json};

use super::rest::File;
use crate::text::{REPLY_LIMIT, split};

/// IS_COMPONENTS_V2: the message is made of components alone, with no content or embeds.
pub const FLAG: u64 = 1 << 15;
/// Discord's limits for one message: characters over all its text, and components.
const TEXT_LIMIT: usize = 4000;
const COMPONENTS: usize = 40;
const GALLERY: usize = 10;
const SECTIONS: usize = 10;
const LABEL: usize = 100;

/// A piece of a reply: text, or a section written as <details><summary>Label | note</summary>body</details>.
#[derive(Debug, PartialEq)]
enum Block<'a> {
    Text(&'a str),
    Section { label: String, note: Option<String>, open: bool, body: &'a str },
}

/// The next <details in text that isn't inside a code block.
fn details(text: &str) -> Option<usize> {
    let mut from = 0;
    loop {
        let at = from + text[from..].find("<details")?;
        match text[from..at].find("```") {
            None => return Some(at),
            Some(fence) => {
                let inside = from + fence + 3;
                from = inside + text[inside..].find("```")? + 3;
            }
        }
    }
}

/// A label shows as plain text, so its Markdown marks go.
fn label(text: &str) -> String {
    text.replace("**", "").replace(['`', '\n'], " ").trim().trim_start_matches(['#', ' ']).chars().take(LABEL).collect()
}

/// A reply cut into text and sections; None when it has no section, or one that isn't well formed.
fn blocks(text: &str) -> Option<Vec<Block<'_>>> {
    let mut found = Vec::new();
    let mut rest = text;
    let mut sections = 0;
    while let Some(start) = details(rest) {
        let before = rest[..start].trim();
        if !before.is_empty() {
            found.push(Block::Text(before));
        }
        let (tag, inner) = rest[start..].split_once('>')?;
        let (inner, after) = inner.split_once("</details>")?;
        let (head, body) = inner.trim_start().strip_prefix("<summary>")?.split_once("</summary>")?;
        let body = body.trim();
        let (head, note) = head.split_once('|').map_or((head, None), |(head, note)| (head, Some(label(note)).filter(|note| !note.is_empty())));
        let head = label(head);
        if head.is_empty() || body.is_empty() || details(body).is_some() {
            return None;
        }
        found.push(Block::Section { label: head, note, open: tag.contains(" open"), body });
        sections += 1;
        rest = after;
    }
    let rest = rest.trim();
    if !rest.is_empty() {
        found.push(Block::Text(rest));
    }
    (sections > 0).then_some(found)
}

/// A reply with its sections written out under bold labels, for a message that can't have sections.
pub fn flat(text: &str) -> String {
    let Some(first) = details(text) else { return text.to_owned() };
    let Some(blocks) = blocks(text) else {
        let (before, rest) = text.split_at(first);
        let rest =
            rest.replace("<details open>", "").replace("<details>", "").replace("</details>", "").replace("<summary>", "**").replace("</summary>", "**\n");
        return format!("{before}{rest}");
    };
    let written = blocks.iter().map(|block| match block {
        Block::Text(text) => (*text).to_owned(),
        Block::Section { label, note, body, .. } => format!("**{label}**{}\n{body}", note.as_ref().map(|note| format!(" ({note})")).unwrap_or_default()),
    });
    written.collect::<Vec<_>>().join("\n\n")
}

/// The messages a reply goes out as: one when its sections fit, else plain text cut at Discord's limit.
pub fn parts(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.chars().count() <= TEXT_LIMIT && blocks(text).is_some() {
        return vec![text.to_owned()];
    }
    split(&flat(text), REPLY_LIMIT)
}

fn written(text: &str) -> Vec<Value> {
    let Some(blocks) = blocks(text) else {
        return if text.trim().is_empty() { Vec::new() } else { vec![json!({ "type": 10, "content": text })] };
    };
    let mut out: Vec<Value> = Vec::new();
    for block in blocks {
        match block {
            Block::Text(text) => out.push(json!({ "type": 10, "content": text })),
            Block::Section { label, note, open, body } => {
                let mut item = json!({ "label": label, "components": [{ "type": 10, "content": body }] });
                if let Some(note) = note {
                    item["description"] = note.into();
                }
                if open {
                    item["expanded"] = true.into();
                }
                match out.last_mut().filter(|last| last["type"] == 24).and_then(|last| last["items"].as_array_mut()) {
                    Some(items) if items.len() < SECTIONS => items.push(item),
                    _ => out.push(json!({ "type": 24, "items": [item] })),
                }
            }
        }
    }
    out
}

/// How many components Discord counts: nested ones too.
fn count(components: &[Value]) -> usize {
    let nested = |value: &Value| {
        let inside = ["components", "items", "groups"].iter().filter_map(|key| value[*key].as_array()).flatten();
        inside
            .map(|item| if item["type"].is_u64() { count(std::slice::from_ref(item)) } else { count(item["components"].as_array().map_or(&[], Vec::as_slice)) })
            .sum::<usize>()
    };
    components.iter().map(|component| 1 + nested(component)).sum()
}

/// A message's components when it has sections, with its buttons. None when plain text says it all, or it
/// carries a file that isn't an image: Discord previews audio, video and text only in a plain message.
pub fn rich(text: &str, files: &[File], buttons: Option<&Value>) -> Option<Vec<Value>> {
    if blocks(text).is_none() || text.chars().count() > TEXT_LIMIT || files.iter().any(|file| crate::image::image_type(&file.bytes).is_none()) {
        return None;
    }
    let mut out = written(text);
    out.extend(files.chunks(GALLERY).map(|files| {
        let items: Vec<Value> =
            files.iter().map(|file| json!({ "media": { "url": format!("attachment://{}", file.name) }, "spoiler": file.spoiler })).collect();
        json!({ "type": 12, "items": items })
    }));
    out.extend(buttons.cloned());
    (count(&out) <= COMPONENTS).then_some(out)
}

/// The components of one of imp's messages with its text replaced: its images and buttons stay.
pub fn edited(components: &Value, text: &str) -> Vec<Value> {
    written(text).into_iter().chain(kept(components, |kind| matches!(kind, 1 | 12 | 13))).collect()
}

/// The components of one of imp's messages without its buttons, ending in a note of what came of them.
pub fn settled(components: &Value, note: Option<&str>) -> Vec<Value> {
    kept(components, |kind| kind != 1).chain(note.map(|note| json!({ "type": 10, "content": note }))).collect()
}

/// A sent message's components of some types, as they can be sent again.
fn kept(components: &Value, keep: impl Fn(u64) -> bool) -> impl Iterator<Item = Value> {
    components.as_array().into_iter().flatten().filter(move |part| part["type"].as_u64().is_some_and(&keep)).cloned().map(|mut part| {
        for item in part["items"].as_array_mut().into_iter().flatten() {
            // An uploaded image is named again; its link expires.
            if item["media"]["attachment_id"].is_string() {
                item["media"] = json!({ "url": format!("attachment://{}", file_name(&item["media"])) });
            }
        }
        if part["type"] == 13 {
            part["file"] = json!({ "url": format!("attachment://{}", file_name(&part["file"])) });
        }
        part
    })
}

fn file_name(media: &Value) -> String {
    media["url"].as_str().unwrap_or_default().split(['?', '#']).next().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_owned()
}

/// Gives each image a name a component can point at: plain characters, no two the same.
pub fn name_images(files: &mut [File]) {
    let mut used: Vec<String> = Vec::new();
    for (index, file) in files.iter_mut().enumerate() {
        if crate::image::image_type(&file.bytes).is_some() {
            file.name =
                file.name.chars().map(|letter| if letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_') { letter } else { '_' }).collect();
            if used.contains(&file.name) {
                file.name = format!("{index}-{}", file.name);
            }
        }
        used.push(file.name.clone());
    }
}

/// Turns a message made of components (imp's or another bot's) into one with content, as the rest of
/// imp reads messages: its text, its sections as they are written, and its files as attachments.
pub fn fold(message: &mut Value) {
    if !message.is_object() {
        return;
    }
    fold(&mut message["referenced_message"]);
    if message["referenced_message"].is_null() {
        // Indexing made the key; a missing and a null reference read the same.
        message.as_object_mut().map(|fields| fields.remove("referenced_message"));
    }
    if message["flags"].as_u64().unwrap_or(0) & FLAG == 0 {
        return;
    }
    let components = message["components"].take();
    let (mut text, mut files) = (Vec::new(), Vec::new());
    read(&components, &mut text, &mut files);
    message["content"] = text.join("\n").into();
    message["components"] = json!([]);
    let mut attachments = message["attachments"].as_array().cloned().unwrap_or_default();
    for file in files {
        if !attachments.iter().any(|known| known["id"] == file["id"]) {
            attachments.push(file);
        }
    }
    message["attachments"] = attachments.into();
}

fn read(components: &Value, text: &mut Vec<String>, files: &mut Vec<Value>) {
    for part in components.as_array().into_iter().flatten() {
        match part["type"].as_u64() {
            Some(10) => text.extend(part["content"].as_str().map(str::to_owned)),
            Some(9 | 17) => read(&part["components"], text, files),
            Some(12) => {
                for item in part["items"].as_array().into_iter().flatten() {
                    // A shared card's words are in its picture, and here.
                    text.extend(item["description"].as_str().map(str::to_owned));
                    files.extend(attachment(&item["media"], None));
                }
            }
            Some(13) => files.extend(attachment(&part["file"], part["size"].as_u64())),
            Some(24) => {
                for item in part["items"].as_array().into_iter().flatten() {
                    let mut body = Vec::new();
                    read(&item["components"], &mut body, files);
                    let note = item["description"].as_str().map(|note| format!(" | {note}")).unwrap_or_default();
                    text.push(format!("<details><summary>{}{note}</summary>\n{}\n</details>", item["label"].as_str().unwrap_or_default(), body.join("\n")));
                }
            }
            _ => {}
        }
    }
}

/// An uploaded file a component shows, as Discord describes an attachment.
fn attachment(media: &Value, size: Option<u64>) -> Option<Value> {
    let id = media["attachment_id"].as_str()?;
    let url = media["url"].as_str()?;
    Some(json!({
        "content_type": media["content_type"], "filename": file_name(media), "height": media["height"], "id": id,
        "proxy_url": media["proxy_url"].as_str().unwrap_or(url), "size": size.unwrap_or(0), "url": url, "width": media["width"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: &str = "Go on the 14th.\n<details><summary>**Friday** | Arrive</summary>\n- Train at 5\n</details>\n<details open><summary>Saturday</summary>\n- Hike\n</details>\nBook by Thursday.";

    fn image(name: &str) -> File {
        File { bytes: vec![0xFF, 0xD8, 0xFF, 0], name: name.into(), spoiler: false }
    }

    #[test]
    fn sections_become_one_collapsible_between_the_text_around_them() {
        let out = rich(LONG, &[], None).unwrap();
        assert_eq!(out.iter().map(|part| part["type"].as_u64().unwrap()).collect::<Vec<_>>(), [10, 24, 10]);
        let friday = json!({ "label": "Friday", "description": "Arrive", "components": [{ "type": 10, "content": "- Train at 5" }] });
        assert_eq!(out[1]["items"][0], friday);
        assert_eq!(out[1]["items"][1]["expanded"], true);
        assert_eq!(count(&out), 5);
        assert_eq!(parts(LONG), [LONG]);
    }

    #[test]
    fn sections_read_back_as_written() {
        let buttons = json!({ "type": 1, "components": [] });
        let mut message = json!({ "flags": FLAG | 4, "content": "", "components": rich(LONG, &[], Some(&buttons)).unwrap() });
        let settled = settled(&message["components"], Some("-# Done"));
        assert_eq!(settled.iter().map(|part| part["type"].as_u64().unwrap()).collect::<Vec<_>>(), [10, 24, 10, 10]);
        fold(&mut message);
        let content = message["content"].as_str().unwrap();
        assert!(content.contains("<details><summary>Friday | Arrive</summary>\n- Train at 5\n</details>"), "{content}");
        assert!(content.starts_with("Go on the 14th.\n") && content.ends_with("\nBook by Thursday."));
        assert_eq!(rich(content, &[], None).unwrap()[1]["items"].as_array().unwrap().len(), 2);
        assert_eq!(message["components"], json!([]));
    }

    #[test]
    fn sections_a_message_cannot_have_are_written_out() {
        assert_eq!(flat(LONG), "Go on the 14th.\n\n**Friday** (Arrive)\n- Train at 5\n\n**Saturday**\n- Hike\n\nBook by Thursday.");
        // Too long for one message, unclosed, or in a code block.
        let long = format!("<details><summary>All</summary>{}</details>", "word ".repeat(1000));
        let cut = parts(&long);
        assert!(cut.len() == 3 && cut[0].starts_with("**All**\n") && cut.iter().all(|part| part.chars().count() <= REPLY_LIMIT));
        assert_eq!(flat("a <details><summary>B</summary>c"), "a **B**\nc");
        let code = "```html\n<details><summary>A</summary>b</details>\n```";
        assert_eq!((flat(code).as_str(), rich(code, &[], None)), (code, None));
    }

    #[test]
    fn sections_put_images_in_a_gallery_and_leave_other_files_plain() {
        let buttons = json!({ "type": 1, "components": [{ "type": 2 }, { "type": 2 }] });
        let text = "<details><summary>A</summary>b</details>";
        assert_eq!(rich("hi", &[], Some(&buttons)), None);
        let mut files = vec![image("my cat.jpg"), image("my cat.jpg")];
        files[1].spoiler = true;
        name_images(&mut files);
        let out = rich(text, &files, Some(&buttons)).unwrap();
        assert_eq!(out[1]["items"][0], json!({ "media": { "url": "attachment://my_cat.jpg" }, "spoiler": false }));
        assert_eq!(out[1]["items"][1], json!({ "media": { "url": "attachment://1-my_cat.jpg" }, "spoiler": true }));
        assert_eq!((count(&out), &out[2]), (6, &buttons));
        assert_eq!(rich(text, &[File { bytes: b"a,b".to_vec(), name: "x.csv".into(), spoiler: false }], None), None);
    }

    #[test]
    fn a_folded_message_keeps_its_images_and_the_message_it_answers() {
        let media = json!({ "url": "https://cdn.example/a/cat.png?ex=1", "attachment_id": "123456789012345678", "content_type": "image/png" });
        let answered = json!({ "flags": FLAG, "content": "", "components": [{ "type": 17, "components": [{ "type": 10, "content": "hey" }] }] });
        let mut message = json!({ "flags": FLAG, "components": [{ "type": 12, "items": [{ "media": media, "description": "Toy: 9 points" }] }], "referenced_message": answered });
        fold(&mut message);
        assert_eq!(message["attachments"][0]["filename"], "cat.png");
        assert_eq!(message["content"], "Toy: 9 points");
        assert_eq!(message["referenced_message"]["content"], "hey");
        let mut plain = json!({ "flags": 4, "content": "plain", "components": [], "referenced_message": null });
        fold(&mut plain);
        assert_eq!(plain["content"], "plain");
    }

    #[test]
    fn an_edit_keeps_images_and_the_menu() {
        let gallery = json!({ "type": 12, "items": [{ "media": { "url": "https://cdn.example/a/cat.png?ex=1", "attachment_id": "1" }, "spoiler": true }] });
        let out = edited(&json!([{ "type": 10, "content": "old" }, gallery, { "type": 1, "components": [] }]), "new");
        assert_eq!(out[0], json!({ "type": 10, "content": "new" }));
        assert_eq!(out[1]["items"][0], json!({ "media": { "url": "attachment://cat.png" }, "spoiler": true }));
        assert_eq!((out.len(), &out[2]["type"]), (3, &json!(1)));
    }
}
