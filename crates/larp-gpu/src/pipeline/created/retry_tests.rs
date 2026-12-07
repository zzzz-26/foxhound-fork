use super::registration_tests::TestDir;
use super::*;
use std::fs;
use std::io;

const INJECTED_ERROR: &str = "injected shader write failure";

struct FailAfter {
    file: fs::File,
    remaining: usize,
}

impl Write for FailAfter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 && !bytes.is_empty() {
            return Err(io::Error::other(INJECTED_ERROR));
        }
        let count = self.file.write(&bytes[..bytes.len().min(self.remaining)])?;
        self.remaining -= count;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn note_shader(noted: &Mutex<Option<Noted>>, shader: &Arc<Shader>) {
    let mut record = Record::new(false);
    record.shader(shader);
    let key =
        super::super::make::key_of(std::iter::once((shader.stage, shader.hash.as_str())), None);
    noted
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .note(&key, &record, std::slice::from_ref(shader));
}

fn check_containers(bytes: &[u8], expected: &[&Arc<Shader>]) -> u64 {
    let mut expected = expected.iter();
    let whole = visit_shaders(bytes, |hash, body| {
        let shader = expected
            .next()
            .expect("unexpected or duplicate shader record");
        assert_eq!(&hash.to_hex()[..16], shader.hash.as_str());
        assert_eq!(body.len(), shader.container.len());
        assert!(
            body == shader.container.as_slice(),
            "wrong bytes for shader {}",
            shader.hash
        );
    });
    assert!(expected.next().is_none(), "missing shader record");
    whole
}

#[test]
fn retry_replaces_a_partial_shader_write_before_publishing_recipes() {
    let scratch = TestDir::new();
    let dir = scratch.0.as_path();
    let existing = super::super::shader("compute", b"already committed shader");
    let first = super::super::shader("compute", &vec![0x31; 256 * 1024]);
    let second = super::super::shader("compute", &vec![0x72; 256 * 1024]);
    let noted = Mutex::new(Some(Noted::default()));
    let mut disk = None;
    let shaders_path = dir.join(SHADERS_FILE);
    let recipes_path = dir.join(FILE);

    note_shader(&noted, &existing);
    assert_eq!(
        save_to(dir, &mut disk, &noted, append_shaders)
            .unwrap()
            .unwrap(),
        (1, 1)
    );
    let shaders_before = fs::read(&shaders_path).unwrap();
    let recipes_before = fs::read(&recipes_path).unwrap();

    note_shader(&noted, &first);
    note_shader(&noted, &second);
    let through_first = 4 + first.container.len();
    let fail_after = through_first + 4 + second.container.len() / 2;
    let failed = save_to(dir, &mut disk, &noted, |path, whole, shaders| {
        assert_eq!(whole, shaders_before.len() as u64);
        let file = FailAfter {
            file: open_at(path, whole)?,
            remaining: fail_after,
        };
        let mut out = buffered_writer(file);
        let whole = write_records(
            &mut out,
            whole,
            SHADERS_TAG,
            shaders.iter().map(|shader| shader.container.as_slice()),
        )?;
        out.flush()?;
        Ok(whole)
    });
    assert_eq!(failed.unwrap().unwrap_err().to_string(), INJECTED_ERROR);
    let partial = fs::read(&shaders_path).unwrap();
    assert_eq!(partial.len(), shaders_before.len() + fail_after);
    assert!(partial.starts_with(&shaders_before));
    let complete_prefix = (shaders_before.len() + through_first) as u64;
    assert_eq!(
        check_containers(&partial, &[&existing, &first]),
        complete_prefix
    );
    assert_eq!(
        shader_index(&shaders_path).unwrap(),
        (
            HashSet::from([existing.hash.clone(), first.hash.clone()]),
            complete_prefix
        )
    );
    assert_eq!(fs::read(&recipes_path).unwrap(), recipes_before);

    assert_eq!(
        save_to(dir, &mut disk, &noted, append_shaders)
            .unwrap()
            .unwrap(),
        (2, 3)
    );
    let saved_shaders = fs::read(&shaders_path).unwrap();
    let expected_shaders = [&existing, &first, &second];
    assert_eq!(
        check_containers(&saved_shaders, &expected_shaders),
        saved_shaders.len() as u64
    );
    let saved_recipes = fs::read(&recipes_path).unwrap();
    let (recipes, whole) = parse(&saved_recipes);
    assert_eq!(whole, saved_recipes.len() as u64);
    assert_eq!(recipes.len(), expected_shaders.len());
    for (recipe, shader) in recipes.iter().zip(expected_shaders) {
        assert_eq!(
            recipe.shaders.as_slice(),
            &[(shader.stage, shader.hash.clone())]
        );
    }
}
