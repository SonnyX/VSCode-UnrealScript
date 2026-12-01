use uc_syntax::format::{format, FormatOptions};

#[test]
fn reindents_blocks_cases_labels_and_subobjects() {
    let src = "class A extends Actor;\n  var int X;  \nfunction F(int V)\n{\nif (V > 0 &&\n    V < 3)\n{\n        switch (V)\n  {\n  Case 1:\nX = 1;\n break;\n }\n}\n}\nstate S\n{\nBegin:\n Sleep(1);\n}\ndefaultproperties\n{\nBegin Object Class=StaticMeshComponent Name=M\nHiddenGame=true\nEnd Object\nX=1\n}\n";
    let want = "class A extends Actor;\nvar int X;\nfunction F(int V)\n{\n\tif (V > 0 &&\n\t\tV < 3)\n\t{\n\t\tswitch (V)\n\t\t{\n\t\t\tCase 1:\n\t\t\t\tX = 1;\n\t\t\t\tbreak;\n\t\t}\n\t}\n}\nstate S\n{\nBegin:\n\tSleep(1);\n}\ndefaultproperties\n{\n\tBegin Object Class=StaticMeshComponent Name=M\n\t\tHiddenGame=true\n\tEnd Object\n\tX=1\n}\n";
    let got = format(src, FormatOptions::default());
    assert_eq!(got, want, "\n{}", got);
    assert_eq!(format(&got, FormatOptions::default()), got);
}

#[test]
fn keeps_column0_comments_and_directives() {
    let src = "function F()\n{\n//\tDisabled();\n`if(`isdefined(X))\n  Foo();\n`endif\n}\n";
    let got = format(src, FormatOptions::default());
    assert_eq!(
        got,
        "function F()\n{\n//\tDisabled();\n`if(`isdefined(X))\n\tFoo();\n`endif\n}\n"
    );
}
