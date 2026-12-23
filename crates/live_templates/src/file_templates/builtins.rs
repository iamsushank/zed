//! The file templates that ship with the editor, with the includes and code templates they
//! `#parse`.

use super::{FileTemplate, FileTemplateKind, NameStyle, PackageStyle, TemplateFragment};

struct Builtin {
    id: &'static str,
    name: &'static str,
    extension: &'static str,
    name_style: NameStyle,
    package_style: Option<PackageStyle>,
    dotted_packages: bool,
    default_name: &'static str,
    /// Id, label, body and the extension when it differs from the template's.
    kinds: &'static [(
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
    )],
}

pub fn builtin_file_templates() -> Vec<FileTemplate> {
    TEMPLATES
        .iter()
        .map(|builtin| FileTemplate {
            id: builtin.id.to_string(),
            name: builtin.name.to_string(),
            extension: builtin.extension.to_string(),
            name_style: builtin.name_style,
            package_style: builtin.package_style,
            dotted_packages: builtin.dotted_packages,
            default_name: builtin.default_name.to_string(),
            kinds: builtin
                .kinds
                .iter()
                .map(|(id, label, body, extension)| FileTemplateKind {
                    id: id.to_string(),
                    label: label.to_string(),
                    body: body.to_string(),
                    extension: extension.map(str::to_string),
                    ..FileTemplateKind::default()
                })
                .collect(),
            ..FileTemplate::default()
        })
        .collect()
}

/// The fragments of the Includes tab.
pub fn builtin_includes() -> Vec<TemplateFragment> {
    fragments(INCLUDES)
}

/// The fragments of the Code tab.
pub fn builtin_code_templates() -> Vec<TemplateFragment> {
    fragments(CODE_TEMPLATES)
}

fn fragments(definitions: &[(&str, &str, &str)]) -> Vec<TemplateFragment> {
    definitions
        .iter()
        .map(|(name, description, body)| TemplateFragment {
            name: name.to_string(),
            body: body.to_string(),
            description: description.to_string(),
        })
        .collect()
}

const INCLUDES: &[(&str, &str, &str)] = &[("File Header", "", "")];

const CODE_TEMPLATES: &[(&str, &str, &str)] = &[
    (
        "JUnit5 Test Method",
        "Java Class › JUnit 5 Test",
        r#"@Test
void test() {
    $END$
}
"#,
    ),
    (
        "Kotlin JUnit5 Test Method",
        "Kotlin Class/File › JUnit 5 Test",
        r#"@Test
fun test() {
    $END$
}
"#,
    ),
    (
        "Go Test Function",
        "Go File › Test file",
        "func Test$NAME$(t *testing.T) {\n\t$END$\n}\n",
    ),
    (
        "Zig Test Function",
        "Zig File › Test file",
        r#"test "$NAME$" {
    $END$
}
"#,
    ),
    (
        "Rust Test Function",
        "Rust File › Test module",
        r#"#[test]
fn it_works() {
    $END$
}
"#,
    ),
    (
        "Vitest Test",
        "TypeScript File › Test",
        r#"it("works", () => {
  $END$
});
"#,
    ),
    (
        "PHPUnit Test Method",
        "PHP Class › PHPUnit Test",
        r#"public function testSomething(): void
{
    $END$
}
"#,
    ),
    (
        "pytest Test Function",
        "Python File › Test (pytest)",
        r#"def test_$NAME$():
    $END$
"#,
    ),
];

const TEMPLATES: &[Builtin] = &[
    Builtin {
        id: "file",
        name: "File",
        extension: "",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[("file", "File", "$END$", None)],
    },
    Builtin {
        id: "rust",
        name: "Rust File",
        extension: "rs",
        name_style: NameStyle::Snake,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "module",
                "Module",
                r#"$END$
"#,
                None,
            ),
            (
                "struct",
                "Struct",
                r#"pub struct $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "test",
                "Test module",
                r#"#[cfg(test)]
mod tests {
    use super::*;

    #parse("Rust Test Function")
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "typescript",
        name: "TypeScript File",
        extension: "ts",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "file",
                "File",
                r#"$END$
"#,
                None,
            ),
            (
                "class",
                "Class",
                r#"export class $NAME$ {
  $END$
}
"#,
                None,
            ),
            (
                "test",
                "Test",
                r#"import { describe, expect, it } from "vitest";

describe("$NAME$", () => {
  #parse("Vitest Test")
});
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "tsx",
        name: "React Component",
        extension: "tsx",
        name_style: NameStyle::Pascal,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "component",
                "Function component",
                r#"export interface $NAME$Props {}

export function $NAME$(props: $NAME$Props) {
  return <div>$END$</div>;
}
"#,
                None,
            ),
            (
                "styled",
                "Component with CSS module",
                r#"import styles from "./$NAME$.module.css";

export function $NAME$() {
  return <div className={styles.root}>$END$</div>;
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "vue",
        name: "Vue Component",
        extension: "vue",
        name_style: NameStyle::Pascal,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "composition",
                "Composition API",
                r#"<script setup lang="ts">
$END$
</script>

<template>
  <div></div>
</template>

<style scoped>

</style>
"#,
                None,
            ),
            (
                "options",
                "Options API",
                r#"<script lang="ts">
import { defineComponent } from "vue";

export default defineComponent({
  name: "$NAME$",
});
</script>

<template>
  <div>$END$</div>
</template>

<style scoped>

</style>
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "svelte",
        name: "Svelte Component",
        extension: "svelte",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "component",
            "Svelte Component",
            r#"<script>
  $END$
</script>
"#,
            None,
        )],
    },
    Builtin {
        id: "javascript",
        name: "JavaScript File",
        extension: "js",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "file",
            "File",
            r#"$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "python",
        name: "Python File",
        extension: "py",
        name_style: NameStyle::Snake,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "module",
                "Module",
                r#""""$NAME$ module."""

$END$
"#,
                None,
            ),
            (
                "class",
                "Class",
                r#"class $NAME$:
    def __init__(self):
        $END$
"#,
                None,
            ),
            (
                "test",
                "Test (pytest)",
                r#"#parse("pytest Test Function")
"#,
                None,
            ),
            (
                "script",
                "Script",
                r#"def main():
    $END$


if __name__ == "__main__":
    main()
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "jupyter",
        name: "Jupyter Notebook",
        extension: "ipynb",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "notebook",
                "Notebook",
                r#"{
 "cells": [],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"#,
                None,
            ),
            (
                "titled",
                "Notebook with a title",
                r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "cell-title",
   "metadata": {},
   "source": [
    "# $NAME$"
   ]
  }
 ],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##,
                None,
            ),
        ],
    },
    Builtin {
        id: "go",
        name: "Go File",
        extension: "go",
        name_style: NameStyle::Snake,
        package_style: Some(PackageStyle::Go),
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "file",
                "Empty file",
                r#"package $PACKAGE$

$END$
"#,
                None,
            ),
            (
                "test",
                "Test file",
                r#"package $PACKAGE$

import "testing"

#parse("Go Test Function")
"#,
                None,
            ),
            (
                "main",
                "Main",
                "package main\n\nfunc main() {\n\t$END$\n}\n",
                None,
            ),
        ],
    },
    Builtin {
        id: "go-mod",
        name: "Go Module",
        extension: "mod",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "go",
        kinds: &[(
            "module",
            "Module",
            r#"module $PROJECT_NAME$

go 1.20
"#,
            None,
        )],
    },
    Builtin {
        id: "cpp-source",
        name: "C/C++ Source File",
        extension: "cpp",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "cpp",
                "C++ source",
                r#"$END$
"#,
                None,
            ),
            (
                "c",
                "C source",
                r#"$END$
"#,
                Some("c"),
            ),
        ],
    },
    Builtin {
        id: "cpp-header",
        name: "C/C++ Header File",
        extension: "h",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "h",
                "Header",
                r#"#pragma once

$END$
"#,
                None,
            ),
            (
                "hpp",
                "C++ header",
                r#"#pragma once

$END$
"#,
                Some("hpp"),
            ),
        ],
    },
    Builtin {
        id: "zig",
        name: "Zig File",
        extension: "zig",
        name_style: NameStyle::Snake,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "file",
                "Empty file",
                r#"$END$
"#,
                None,
            ),
            (
                "main",
                "Main",
                r#"pub fn main() !void {
    $END$
}
"#,
                None,
            ),
            (
                "test",
                "Test file",
                r#"#parse("Zig Test Function")
"#,
                None,
            ),
            (
                "struct",
                "Struct",
                r#"pub const $NAME$ = struct {
    $END$
};
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "php",
        name: "PHP File",
        extension: "php",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "file",
            "File",
            r#"<?php

$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "php-class",
        name: "PHP Class",
        extension: "php",
        name_style: NameStyle::Pascal,
        package_style: Some(PackageStyle::Php),
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "class",
                "Class",
                r#"<?php

namespace $PACKAGE$;

#parse("File Header")
class $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "interface",
                "Interface",
                r#"<?php

namespace $PACKAGE$;

#parse("File Header")
interface $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "trait",
                "Trait",
                r#"<?php

namespace $PACKAGE$;

#parse("File Header")
trait $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "enum",
                "Enum",
                r#"<?php

namespace $PACKAGE$;

#parse("File Header")
enum $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "test",
                "PHPUnit Test",
                r#"<?php

namespace $PACKAGE$;

use PHPUnit\Framework\TestCase;

#parse("File Header")
final class $NAME$ extends TestCase
{
    #parse("PHPUnit Test Method")
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "java",
        name: "Java Class",
        extension: "java",
        name_style: NameStyle::Pascal,
        package_style: Some(PackageStyle::Jvm),
        dotted_packages: true,
        default_name: "",
        kinds: &[
            (
                "class",
                "Class",
                r#"package $PACKAGE$;

#parse("File Header")
public class $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "interface",
                "Interface",
                r#"package $PACKAGE$;

#parse("File Header")
public interface $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "enum",
                "Enum",
                r#"package $PACKAGE$;

#parse("File Header")
public enum $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "record",
                "Record",
                r#"package $PACKAGE$;

#parse("File Header")
public record $NAME$($END$) {
}
"#,
                None,
            ),
            (
                "annotation",
                "Annotation",
                r#"package $PACKAGE$;

#parse("File Header")
public @interface $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "exception",
                "Exception",
                r#"package $PACKAGE$;

#parse("File Header")
public class $NAME$ extends java.lang.Exception {
    $END$
}
"#,
                None,
            ),
            (
                "test",
                "JUnit 5 Test",
                r#"package $PACKAGE$;

import org.junit.jupiter.api.Test;

import static org.junit.jupiter.api.Assertions.*;

#parse("File Header")
class $NAME$ {

    #parse("JUnit5 Test Method")
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "csharp",
        name: "C# Class",
        extension: "cs",
        name_style: NameStyle::Pascal,
        package_style: Some(PackageStyle::Csharp),
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "class",
                "Class",
                r#"namespace $PACKAGE$;

#parse("File Header")
public class $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "interface",
                "Interface",
                r#"namespace $PACKAGE$;

#parse("File Header")
public interface $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "struct",
                "Struct",
                r#"namespace $PACKAGE$;

#parse("File Header")
public struct $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "enum",
                "Enum",
                r#"namespace $PACKAGE$;

#parse("File Header")
public enum $NAME$
{
    $END$
}
"#,
                None,
            ),
            (
                "record",
                "Record",
                r#"namespace $PACKAGE$;

#parse("File Header")
public record $NAME$
{
    $END$
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "kotlin",
        name: "Kotlin Class/File",
        extension: "kt",
        name_style: NameStyle::Pascal,
        package_style: Some(PackageStyle::Jvm),
        dotted_packages: true,
        default_name: "",
        kinds: &[
            (
                "class",
                "Class",
                r#"package $PACKAGE$

#parse("File Header")
class $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "file",
                "File",
                r#"package $PACKAGE$

$END$
"#,
                None,
            ),
            (
                "interface",
                "Interface",
                r#"package $PACKAGE$

#parse("File Header")
interface $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "data",
                "Data class",
                r#"package $PACKAGE$

#parse("File Header")
data class $NAME$($END$)
"#,
                None,
            ),
            (
                "enum",
                "Enum class",
                r#"package $PACKAGE$

#parse("File Header")
enum class $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "object",
                "Object",
                r#"package $PACKAGE$

#parse("File Header")
object $NAME$ {
    $END$
}
"#,
                None,
            ),
            (
                "test",
                "JUnit 5 Test",
                r#"package $PACKAGE$

import org.junit.jupiter.api.Test
import org.junit.jupiter.api.Assertions.*

#parse("File Header")
class $NAME$ {

    #parse("Kotlin JUnit5 Test Method")
}
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "html",
        name: "HTML File",
        extension: "html",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "html5",
                "HTML 5 file",
                r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>$NAME$</title>
</head>
<body>
$END$
</body>
</html>
"#,
                None,
            ),
            (
                "fragment",
                "Fragment",
                r#"$END$
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "razor",
        name: "Razor File",
        extension: "cshtml",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "view",
                "View",
                r#"@{
    ViewData["Title"] = "$NAME$";
}

<h1>@ViewData["Title"]</h1>
$END$
"#,
                None,
            ),
            (
                "partial",
                "Partial View",
                r#"$END$
"#,
                None,
            ),
            (
                "layout",
                "Layout",
                r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>@ViewData["Title"]</title>
</head>
<body>
    @RenderBody()
    $END$
    @await RenderSectionAsync("Scripts", required: false)
</body>
</html>
"#,
                None,
            ),
            (
                "page",
                "Razor Page",
                r#"@page
@{
    ViewData["Title"] = "$NAME$";
}

<h1>@ViewData["Title"]</h1>
$END$
"#,
                None,
            ),
            (
                "component",
                "Razor Component",
                r#"<h3>$NAME$</h3>

@code {
    $END$
}
"#,
                Some("razor"),
            ),
        ],
    },
    Builtin {
        id: "markdown",
        name: "Markdown File",
        extension: "md",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "md",
            "Markdown file",
            r#"# $NAME$

$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "stylesheet",
        name: "Stylesheet",
        extension: "css",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "css",
                "CSS File",
                r#"$END$
"#,
                None,
            ),
            (
                "scss",
                "SCSS File",
                r#"$END$
"#,
                Some("scss"),
            ),
            (
                "sass",
                "Sass File",
                r#"$END$
"#,
                Some("sass"),
            ),
            (
                "less",
                "Less File",
                r#"$END$
"#,
                Some("less"),
            ),
        ],
    },
    Builtin {
        id: "json",
        name: "JSON File",
        extension: "json",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "json",
            "JSON file",
            r#"{
  $END$
}
"#,
            None,
        )],
    },
    Builtin {
        id: "yaml",
        name: "YAML File",
        extension: "yaml",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "yaml",
            "YAML file",
            r#"$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "toml",
        name: "TOML File",
        extension: "toml",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[(
            "toml",
            "TOML file",
            r#"$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "shell",
        name: "Shell Script",
        extension: "sh",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "",
        kinds: &[
            (
                "bash",
                "Bash script",
                r#"#!/usr/bin/env bash
set -euo pipefail

$END$
"#,
                None,
            ),
            (
                "sh",
                "POSIX sh script",
                r#"#!/bin/sh

$END$
"#,
                None,
            ),
            (
                "zsh",
                "Zsh script",
                r#"#!/usr/bin/env zsh

$END$
"#,
                Some("zsh"),
            ),
        ],
    },
    Builtin {
        id: "dockerfile",
        name: "Dockerfile",
        extension: "",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "Dockerfile",
        kinds: &[(
            "dockerfile",
            "Dockerfile",
            r#"FROM $END$
"#,
            None,
        )],
    },
    Builtin {
        id: "editorconfig",
        name: "EditorConfig File",
        extension: "",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: ".editorconfig",
        kinds: &[
            (
                "default",
                "Default properties",
                r#"root = true

[*]
charset = utf-8
end_of_line = lf
indent_style = space
indent_size = 4
insert_final_newline = true
trim_trailing_whitespace = true
$END$"#,
                None,
            ),
            (
                "root",
                "Root only",
                r#"root = true

[*]
$END$
"#,
                None,
            ),
        ],
    },
    Builtin {
        id: "gitignore",
        name: ".gitignore File",
        extension: "",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: ".gitignore",
        kinds: &[(
            "gitignore",
            ".gitignore file",
            r#"$END$
"#,
            None,
        )],
    },
    Builtin {
        id: "tomcat-context",
        name: "Tomcat Context Descriptor",
        extension: "xml",
        name_style: NameStyle::AsIs,
        package_style: None,
        dotted_packages: false,
        default_name: "context",
        kinds: &[(
            "context",
            "Tomcat Context Descriptor (context.xml)",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Context antiJARLocking="true" path="$END$">
</Context>
"#,
            None,
        )],
    },
];
