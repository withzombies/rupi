//! Attachment confirmation, model changes and delivery.
use super::*;

#[tokio::test]
async fn text_only_switch_keeps_a_queued_image_out_of_the_journal() -> Result<()> {
    let (_root, mut ui, _) = testing::project()?;
    ui.submit("/vision on");
    ui.images.push(Image::new("image/png", b"example")?);
    ui.edit = editor("inspect this");
    ui.queue_turn();
    ui.queue.pause();
    let mut other = ui.choice.clone().unwrap();
    other.id = "text".into();
    other.vision = Some(false);
    ui.list.models.push(other);
    ui.choose(1);
    ui.resume_queued();
    assert!(!ui.busy(), "sent an image to a text-only model");
    assert!(ui.queue.paused);
    assert_eq!(ui.queue.items[0].images.len(), 1);
    assert!(ui.journal.as_ref().unwrap().list()?.is_empty());
    ui.choose(0);
    ui.resume_queued();
    assert!(ui.busy(), "lost the user's vision confirmation");
    assert_eq!(ui.last_prompt, "inspect this");
    ui.cancel();
    Ok(())
}

#[tokio::test]
async fn text_model_gets_previous_captions_but_only_a_vision_model_gets_the_pixels() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    ui.submit("/vision on");
    let mut text = ui.choice.clone().unwrap();
    text.id = "text".into();
    text.vision = Some(false);
    ui.list.models.push(text);
    ui.images.push(Image::new("image/png", b"pixels")?);
    for (id, prompt, images) in [(0, "caption", 1), (1, "follow up", 0), (0, "look again", 1)] {
        ui.choose(id);
        ui.submit(prompt);
        let request = model.next(&mut ui).await;
        assert_eq!(request.images, images);
        assert!(request.users[0].starts_with("caption"));
        request.answer("done");
        model.finish(&mut ui, "done").await;
    }
    Ok(())
}
#[tokio::test]
async fn a_long_composer_caption_still_requires_file_confirmation() {
    let mut ui = testing::ui_with_model();
    ui.submit("/vision on");
    let caption = "check this line\n".repeat(130);
    ui.paste_text(&format!("'/tmp/some file.PNG' {caption}"));
    let text = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&text);
    assert!(ui.panel == Panel::Import);
    let import = ui.import.as_ref().unwrap();
    assert_eq!(import.paths, [PathBuf::from("/tmp/some file.PNG")]);
    assert_eq!(ui.pastes.expand(import.prompt.as_ref().unwrap()), caption);
    ui.key(KeyEvent::new(K::Esc, Mod::NONE));
    assert_eq!(
        ui.pastes.expand(&ui.edit.lines().join("\n")),
        format!("'/tmp/some file.PNG' {caption}")
    );
    assert!(ui.images.is_empty());
}

#[tokio::test]
async fn confirm_sends_a_folded_caption_once_and_only_after_consent() -> Result<()> {
    let (_root, mut ui, mut model) = testing::project()?;
    let path = ui.settings.workspace.root().join("one picture.png");
    image::RgbaImage::new(3, 2).save(&path)?;
    ui.submit("/vision on");
    let caption = format!("A literal [pasted 1 lines #1]\n{}\n", "🙂".repeat(300));
    ui.paste_text(&format!("'{}' {}", path.display(), caption));
    let text = ui.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
    ui.submit(&text);
    assert!(ui.panel == Panel::Import);
    assert!(testing::render(&mut ui, 80, 30).contains("A literal"));
    ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
    assert!(!ui.busy() && ui.panel == Panel::Import);
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    let request = model.next(&mut ui).await;
    assert_eq!(request.images, 1);
    assert_eq!(request.users, [caption]);
    request.answer("ok");
    model.finish(&mut ui, "ok").await;
    assert!(ui.images.is_empty());
    Ok(())
}

#[test]
fn importing_a_missing_file_leaves_draft_and_prior_images_intact() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut ui = testing::ui_with_model();
    ui.settings.workspace = Workspace::new(d.path())?;
    ui.submit("/vision on");
    ui.images.push(Image::new("image/png", b"previous")?);
    ui.edit = editor("draft");
    ui.paste_text(&format!("'{}'", d.path().join("missing.png").display()));
    assert!(ui.panel == Panel::Import);
    ui.key(KeyEvent::new(K::Char('y'), Mod::NONE));
    assert!(ui.panel == Panel::None);
    assert_eq!(ui.images.len(), 1);
    assert_eq!(ui.edit.lines(), ["draft"]);
    assert!(!ui.busy());
    Ok(())
}

#[tokio::test]
async fn uncaptioned_images_use_one_default_in_the_editor_queue_and_upload_review() -> Result<()> {
    for origin in ["editor", "queue", "upload"] {
        let (_root, mut ui, mut model) = testing::project()?;
        ui.submit("/vision on");
        let image = ui.settings.workspace.root().join("a photo.png");
        image::RgbaImage::new(6, 4).save(&image)?;
        match origin {
            "upload" => {
                ui.submit(&format!("'{}'", image.display()));
                assert!(ui.panel == Panel::Import);
                testing::key(&mut ui, K::Enter, Mod::NONE);
            }
            "queue" => {
                ui.submit("first");
                ui.images.push(Image::new("image/png", b"pixels")?);
                testing::key(&mut ui, K::Tab, Mod::NONE);
                model.complete(&mut ui, "answer").await;
            }
            _ => {
                ui.submit("/attach 'a photo.png'");
                assert!(ui.panel == Panel::Import);
                testing::key(&mut ui, K::Char('y'), Mod::NONE);
                assert!(!ui.busy());
                ui.submit("   ");
            }
        }
        let request = model.next(&mut ui).await;
        assert_eq!(request.images, 1, "{origin}");
        assert_eq!(
            request.users.last().unwrap(),
            "Describe the attached images.",
            "{origin}"
        );
        request.answer("a photo");
        model.finish(&mut ui, "a photo").await;
    }
    Ok(())
}

#[test]
fn pasted_files_and_clipboard_images_share_one_limit_and_detach_is_explicit() -> Result<()> {
    let mut ui = testing::ui_with_model();
    let picture = Image::new("image/png", b"photo")?;
    ui.clipboard = Box::new(testing::MemoryClipboard(Some(clipboard::Content::Picture(
        picture,
    ))));
    ui.submit("/vision");
    ui.submit("/paste");
    assert!(ui.images.is_empty());
    ui.submit("/vision on");
    for _ in 0..5 {
        ui.submit("/paste");
    }
    assert_eq!(ui.images.len(), 4);
    ui.submit("/attach 'photo.png'");
    assert!(ui.panel == Panel::None);
    assert_eq!(ui.edit.lines(), ["/attach 'photo.png'"]);
    ui.submit("/detach typo");
    assert_eq!(ui.images.len(), 4);
    ui.submit("/detach");
    assert_eq!(ui.images.len(), 3);
    ui.submit("/detach all");
    assert!(ui.images.is_empty());
    ui.submit("/attach");
    assert!(ui.panel == Panel::None);
    Ok(())
}
