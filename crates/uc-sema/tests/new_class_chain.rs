//! `new(Outer) Seats[i].LightClass`: the class expression of `new` may index an array.
use std::path::PathBuf;
use uc_sema::*;

#[test]
fn new_with_indexed_class_expression() {
    let mut w = Workspace::new();
    for (path, text) in [
        ("/src/Core/Classes/Object.uc", "class Object native;\n"),
        ("/src/Test/Classes/Light.uc", "class Light extends Object;\n"),
        (
            "/src/Test/Classes/Car.uc",
            "class Car extends Object;\nstruct Seat { var class<Light> LightClass; var Light L; };\nvar array<Seat> Seats;\nfunction Go(int i) {\n  Seats[i].L = new(self) Seats[i].LightClass;\n}\n",
        ),
    ] {
        let (fd, _) = uc_sema::index::summarize(PathBuf::from(path), text.into());
        w.upsert(fd, None);
    }
    w.refresh();
    let f = w.file_id(std::path::Path::new("/src/Test/Classes/Car.uc")).unwrap();
    let text = w.file(f).text.clone();
    let off = text.rfind("LightClass").unwrap() as u32;
    let o = w.occurrence_at(f, off).expect("occurrence");
    assert!(o.sym.is_some(), "LightClass after new(..) Seats[i] unresolved");
    assert_eq!(o.ty, Some(Ty::Class(Some("light".into()))));
}
