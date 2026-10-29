import Foundation

private func words(_ s: String) -> [String] { s.split(separator: " ").map(String.init) }

private let cBlock = SpanRule("/*", "*/", .comment, multiline: true)
private let cLine = SpanRule("//", "", .comment)
private let hashLine = SpanRule("#", "", .comment)
private let dq = SpanRule("\"", "\"", .string, escape: "\\")
private let sq = SpanRule("'", "'", .string, escape: "\\")
private let funcCall = PatternRule("[A-Za-z_][A-Za-z0-9_]*(?=\\s*\\()", .function)

enum BuiltinLanguages {
    static let all: [LanguageDefinition] = [
        LanguageDefinition(
            name: "Swift", extensions: ["swift"],
            spans: [cBlock, cLine, SpanRule("\"\"\"", "\"\"\"", .string, escape: "\\", multiline: true), dq,
                    SpanRule("#", "", .preprocessor, lineStart: true)],
            keywords: words("associatedtype class deinit enum extension fileprivate func import init inout internal let open operator private precedencegroup protocol public rethrows static struct subscript typealias var break case catch continue default defer do else fallthrough for guard if in repeat return throw switch where while as is try await async throws actor some any nonisolated isolated lazy weak unowned mutating nonmutating override required convenience final dynamic indirect get set willSet didSet consume borrowing consuming macro package"),
            types: words("Int Int8 Int16 Int32 Int64 UInt UInt8 UInt16 UInt32 UInt64 Double Float Bool String Character Array Dictionary Set Optional Result Error Void Any AnyObject Self Never Data URL Date"),
            constants: words("true false nil self super"),
            patterns: [PatternRule("@[A-Za-z_]+", .attribute), funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "C", extensions: ["c", "h"],
            spans: [cBlock, cLine, dq, sq, SpanRule("#", "", .preprocessor, lineStart: true)],
            keywords: words("auto break case const continue default do else enum extern for goto if inline register restrict return sizeof static struct switch typedef union volatile while _Bool _Atomic _Noreturn _Static_assert alignas alignof"),
            types: words("char double float int long short signed unsigned void bool size_t ssize_t int8_t int16_t int32_t int64_t uint8_t uint16_t uint32_t uint64_t FILE"),
            constants: words("NULL true false EOF"), patterns: [funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "C++", extensions: ["cpp", "cc", "cxx", "hpp", "hh", "hxx", "mm", "m"],
            spans: [cBlock, cLine, SpanRule("R\"(", ")\"", .string, multiline: true), dq, sq, SpanRule("#", "", .preprocessor, lineStart: true)],
            keywords: words("alignas alignof and asm auto break case catch class const constexpr consteval constinit const_cast continue co_await co_return co_yield decltype default delete do dynamic_cast else enum explicit export extern for friend goto if inline mutable namespace new noexcept not operator or private protected public register reinterpret_cast requires return sizeof static static_assert static_cast struct switch template this thread_local throw try typedef typeid typename union using virtual volatile while override final concept module import @interface @implementation @end @property @protocol @selector"),
            types: words("bool char char8_t char16_t char32_t double float int long short signed unsigned void wchar_t size_t string vector map set unique_ptr shared_ptr id NSString NSInteger"),
            constants: words("true false nullptr NULL nil YES NO self"), patterns: [funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "C#", extensions: ["cs"],
            spans: [cBlock, cLine, SpanRule("@\"", "\"", .string, multiline: true), dq, sq, SpanRule("#", "", .preprocessor, lineStart: true)],
            keywords: words("abstract as base break case catch checked class const continue default delegate do else enum event explicit extern finally fixed for foreach goto if implicit in interface internal is lock namespace new operator out override params private protected public readonly ref return sealed sizeof stackalloc static struct switch this throw try typeof unchecked unsafe using virtual volatile while async await var dynamic get set yield record init"),
            types: words("bool byte char decimal double float int long object sbyte short string uint ulong ushort void"),
            constants: words("true false null"), patterns: [funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "Java", extensions: ["java"],
            spans: [cBlock, cLine, SpanRule("\"\"\"", "\"\"\"", .string, multiline: true), dq, sq],
            keywords: words("abstract assert break case catch class const continue default do else enum extends final finally for goto if implements import instanceof interface native new package private protected public return static strictfp super switch synchronized this throw throws transient try volatile while var record sealed permits yield"),
            types: words("boolean byte char double float int long short void String Object Integer List Map"),
            constants: words("true false null"), patterns: [PatternRule("@[A-Za-z_]+", .attribute), funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "Kotlin", extensions: ["kt", "kts"],
            spans: [cBlock, cLine, SpanRule("\"\"\"", "\"\"\"", .string, multiline: true), dq, sq],
            keywords: words("as break class continue do else for fun if in interface is object package return super this throw try typealias val var when while by catch constructor finally get import init set where data sealed enum open override private protected public internal suspend inline companion lateinit"),
            types: words("Int Long Short Byte Double Float Boolean Char String Unit Any Nothing List Map"),
            constants: words("true false null"), patterns: [PatternRule("@[A-Za-z_]+", .attribute), funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "Go", extensions: ["go"],
            spans: [cBlock, cLine, SpanRule("`", "`", .string, multiline: true), dq, sq],
            keywords: words("break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var"),
            types: words("bool byte complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr any"),
            constants: words("true false nil iota"), patterns: [funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "Rust", extensions: ["rs"],
            spans: [cBlock, cLine, dq, SpanRule("#[", "]", .attribute), SpanRule("#![", "]", .attribute)],
            keywords: words("as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return static struct super trait type unsafe use where while macro_rules"),
            types: words("i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize f32 f64 bool char str String Vec Option Result Box Self"),
            constants: words("true false self Some None Ok Err"), patterns: [PatternRule("[a-z_][a-z0-9_]*!", .function), funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "JavaScript", extensions: ["js", "mjs", "cjs", "jsx"], shebangs: ["node"],
            spans: [cBlock, cLine, SpanRule("`", "`", .string, escape: "\\", multiline: true), dq, sq],
            keywords: words("async await break case catch class const continue debugger default delete do else export extends finally for from function if import in instanceof let new of return static super switch this throw try typeof var void while with yield get set"),
            types: words("Array Object String Number Boolean Promise Map Set Symbol Date RegExp Error JSON Math console window document"),
            constants: words("true false null undefined NaN Infinity"), patterns: [funcCall], identifierChars: "$", commentPrefix: "//"),
        LanguageDefinition(
            name: "TypeScript", extensions: ["ts", "tsx", "mts", "cts"],
            spans: [cBlock, cLine, SpanRule("`", "`", .string, escape: "\\", multiline: true), dq, sq],
            keywords: words("abstract as async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function if implements import in infer instanceof interface is keyof let namespace new of private protected public readonly return satisfies static super switch this throw try type typeof var void while yield get set"),
            types: words("any unknown never string number boolean bigint symbol object void Array Record Partial Promise Map Set"),
            constants: words("true false null undefined"), patterns: [PatternRule("@[A-Za-z_]+", .attribute), funcCall], identifierChars: "$", commentPrefix: "//"),
        LanguageDefinition(
            name: "Python", extensions: ["py", "pyw", "pyi"], shebangs: ["python"],
            spans: [hashLine, SpanRule("\"\"\"", "\"\"\"", .string, escape: "\\", multiline: true),
                    SpanRule("'''", "'''", .string, escape: "\\", multiline: true), dq, sq],
            keywords: words("and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield match case"),
            types: words("int float str bool list dict set tuple bytes object type range Exception"),
            constants: words("True False None self cls"), patterns: [PatternRule("@[A-Za-z_.]+", .attribute), funcCall], commentPrefix: "#"),
        LanguageDefinition(
            name: "Ruby", extensions: ["rb", "rake", "gemspec"], filenames: ["Gemfile", "Rakefile"], shebangs: ["ruby"],
            spans: [hashLine, SpanRule("=begin", "=end", .comment, multiline: true, lineStart: true), dq, sq],
            keywords: words("alias and begin break case class def defined? do else elsif end ensure for if in module next not or redo rescue retry return super then undef unless until when while yield require attr_accessor attr_reader private protected public"),
            constants: words("true false nil self"), patterns: [PatternRule(":[A-Za-z_]+", .constant), PatternRule("@{1,2}[A-Za-z_]+", .variable)], commentPrefix: "#"),
        LanguageDefinition(
            name: "PHP", extensions: ["php"],
            spans: [cBlock, cLine, hashLine, dq, sq],
            keywords: words("abstract and array as break case catch class clone const continue declare default do echo else elseif empty enddeclare endfor endforeach endif endswitch endwhile extends final finally fn for foreach function global if implements include include_once instanceof interface isset list match namespace new or print private protected public readonly require require_once return static switch throw trait try unset use var while yield"),
            constants: words("true false null TRUE FALSE NULL"), caseInsensitive: false,
            patterns: [PatternRule("\\$[A-Za-z_][A-Za-z0-9_]*", .variable), funcCall], commentPrefix: "//"),
        LanguageDefinition(
            name: "Shell", extensions: ["sh", "bash", "zsh", "command"], filenames: [".bashrc", ".zshrc", ".profile", ".bash_profile", ".zprofile"], shebangs: ["sh", "bash", "zsh"],
            spans: [hashLine, SpanRule("\"", "\"", .string, escape: "\\", multiline: true), SpanRule("'", "'", .string, multiline: true)],
            keywords: words("if then else elif fi case esac for select while until do done in function time return exit local export readonly declare unset shift source alias set trap break continue"),
            patterns: [PatternRule("\\$\\{?[A-Za-z_0-9@#?*!-]+\\}?", .variable)], commentPrefix: "#"),
        LanguageDefinition(
            name: "Batch", extensions: ["bat", "cmd"],
            spans: [SpanRule("REM ", "", .comment, lineStart: true), SpanRule("rem ", "", .comment, lineStart: true), SpanRule("::", "", .comment, lineStart: true), dq],
            keywords: words("call cd chdir cls copy del dir echo else endlocal exist exit for goto if in md mkdir move not off on pause popd pushd rd ren set setlocal shift start title type do errorlevel defined"),
            caseInsensitive: true, patterns: [PatternRule("%[A-Za-z0-9_~]*%?", .variable), PatternRule("^\\s*:[A-Za-z0-9_]+", .function)], commentPrefix: "REM "),
        LanguageDefinition(
            name: "PowerShell", extensions: ["ps1", "psm1", "psd1"],
            spans: [SpanRule("<#", "#>", .comment, multiline: true), hashLine, SpanRule("\"", "\"", .string, escape: "`"), SpanRule("'", "'", .string)],
            keywords: words("begin break catch class continue data do dynamicparam else elseif end exit filter finally for foreach from function if in param process return switch throw trap try until using while"),
            caseInsensitive: true, patterns: [PatternRule("\\$[A-Za-z_][A-Za-z0-9_:]*", .variable), PatternRule("[A-Za-z]+-[A-Za-z]+", .function)], commentPrefix: "#"),
        LanguageDefinition(
            name: "SQL", extensions: ["sql"],
            spans: [cBlock, SpanRule("--", "", .comment), SpanRule("'", "'", .string, escape: "\\"), SpanRule("\"", "\"", .variable), SpanRule("`", "`", .variable)],
            keywords: words("select from where and or not insert into values update set delete create table drop alter add column index view join inner left right outer full on as group by order having limit offset union all distinct case when then else end is null like in between exists primary key foreign references constraint default begin commit rollback transaction with returning asc desc unique check grant revoke truncate procedure function trigger declare if replace"),
            types: words("int integer bigint smallint tinyint decimal numeric float real double char varchar text date time timestamp datetime boolean blob json uuid serial"),
            constants: words("true false null"), caseInsensitive: true, commentPrefix: "--"),
        LanguageDefinition(
            name: "HTML", extensions: ["html", "htm", "xhtml", "vue", "svelte"],
            spans: [SpanRule("<!--", "-->", .comment, multiline: true), SpanRule("\"", "\"", .string), SpanRule("'", "'", .string)],
            patterns: [PatternRule("</?[A-Za-z][A-Za-z0-9:-]*", .tag), PatternRule("/?>", .tag), PatternRule("[A-Za-z_:@][A-Za-z0-9_:.-]*(?==)", .attribute), PatternRule("&[A-Za-z0-9#]+;", .constant)],
            identifierChars: "-"),
        LanguageDefinition(
            name: "XML", extensions: ["xml", "plist", "svg", "xsd", "xsl", "xslt", "csproj", "storyboard", "xib"],
            spans: [SpanRule("<!--", "-->", .comment, multiline: true), SpanRule("<![CDATA[", "]]>", .string, multiline: true), SpanRule("\"", "\"", .string), SpanRule("'", "'", .string)],
            patterns: [PatternRule("<[?!]?/?[A-Za-z_][A-Za-z0-9_:.-]*", .tag), PatternRule("[?/]?>", .tag), PatternRule("[A-Za-z_:][A-Za-z0-9_:.-]*(?==)", .attribute), PatternRule("&[A-Za-z0-9#]+;", .constant)],
            identifierChars: "-"),
        LanguageDefinition(
            name: "CSS", extensions: ["css", "scss", "sass", "less"],
            spans: [cBlock, SpanRule("//", "", .comment), dq, sq],
            keywords: words("important media import supports keyframes font-face from to and not only"),
            patterns: [PatternRule("[A-Za-z-]+(?=\\s*:[^:])", .attribute), PatternRule("#[0-9A-Fa-f]{3,8}\\b", .number),
                       PatternRule("[.#][A-Za-z_-][A-Za-z0-9_-]*", .type), PatternRule("\\$[A-Za-z_-]+|--[A-Za-z0-9_-]+", .variable)],
            identifierChars: "-", commentPrefix: "//"),
        LanguageDefinition(
            name: "JSON", extensions: ["json", "jsonc", "json5", "geojson", "ipynb"],
            spans: [cBlock, cLine, dq],
            constants: words("true false null"),
            patterns: [PatternRule("\"(?:[^\"\\\\]|\\\\.)*\"(?=\\s*:)", .attribute)]),
        LanguageDefinition(
            name: "YAML", extensions: ["yml", "yaml"],
            spans: [hashLine, SpanRule("\"", "\"", .string, escape: "\\"), SpanRule("'", "'", .string)],
            constants: words("true false null yes no on off True False Null"),
            patterns: [PatternRule("[^\\s:#][^:#]*?(?=:(\\s|$))", .attribute), PatternRule("---|\\.\\.\\.", .keyword), PatternRule("[&*][A-Za-z0-9_-]+", .variable)],
            commentPrefix: "#"),
        LanguageDefinition(
            name: "TOML", extensions: ["toml"],
            spans: [hashLine, SpanRule("\"\"\"", "\"\"\"", .string, multiline: true), dq, sq, SpanRule("[", "]", .heading, lineStart: true)],
            constants: words("true false"), patterns: [PatternRule("[A-Za-z0-9_.-]+(?=\\s*=)", .attribute)], identifierChars: "-", commentPrefix: "#"),
        LanguageDefinition(
            name: "INI", extensions: ["ini", "cfg", "conf", "properties", "reg", "inf"], filenames: [".gitconfig", ".editorconfig"],
            spans: [SpanRule(";", "", .comment, lineStart: true), SpanRule("#", "", .comment, lineStart: true), SpanRule("[", "]", .heading, lineStart: true), dq],
            patterns: [PatternRule("[^=\\s][^=]*?(?=\\s*=)", .attribute)], commentPrefix: ";"),
        LanguageDefinition(
            name: "Markdown", extensions: ["md", "markdown", "mdown", "mkd"],
            spans: [SpanRule("```", "```", .string, multiline: true, lineStart: true), SpanRule("~~~", "~~~", .string, multiline: true, lineStart: true),
                    SpanRule("#", "", .heading, lineStart: true), SpanRule(">", "", .comment, lineStart: true),
                    SpanRule("`", "`", .string), SpanRule("<!--", "-->", .comment, multiline: true)],
            patterns: [PatternRule("\\*\\*[^*]+\\*\\*|__[^_]+__", .emphasis), PatternRule("(?<![*\\w])\\*[^*\\s][^*]*\\*|(?<!\\w)_[^_\\s][^_]*_", .emphasis),
                       PatternRule("!?\\[[^\\]]*\\]\\([^)]*\\)", .link), PatternRule("<https?://[^>]+>|https?://\\S+", .link),
                       PatternRule("(?:[-*+]|\\d+\\.)(?=\\s)", .keyword)]),
        LanguageDefinition(
            name: "Makefile", extensions: ["mk", "mak"], filenames: ["Makefile", "makefile", "GNUmakefile"],
            spans: [hashLine, dq, sq],
            keywords: words("ifeq ifneq ifdef ifndef else endif include define endef export override .PHONY"),
            patterns: [PatternRule("\\$[({][^)}]+[)}]|\\$[@<^?*%]", .variable), PatternRule("^[A-Za-z0-9_./%-]+(?=\\s*:)", .function)],
            commentPrefix: "#"),
        LanguageDefinition(
            name: "Dockerfile", extensions: ["dockerfile"], filenames: ["Dockerfile", "Containerfile"],
            spans: [hashLine, dq, sq],
            keywords: words("FROM RUN CMD LABEL EXPOSE ENV ADD COPY ENTRYPOINT VOLUME USER WORKDIR ARG ONBUILD STOPSIGNAL HEALTHCHECK SHELL AS"),
            caseInsensitive: true, patterns: [PatternRule("\\$\\{?[A-Za-z_][A-Za-z0-9_]*\\}?", .variable)], commentPrefix: "#"),
        LanguageDefinition(
            name: "Lua", extensions: ["lua"],
            spans: [SpanRule("--[[", "]]", .comment, multiline: true), SpanRule("--", "", .comment), SpanRule("[[", "]]", .string, multiline: true), dq, sq],
            keywords: words("and break do else elseif end for function goto if in local not or repeat return then until while"),
            constants: words("true false nil self"), patterns: [funcCall], commentPrefix: "--"),
        LanguageDefinition(
            name: "Perl", extensions: ["pl", "pm"], shebangs: ["perl"],
            spans: [hashLine, dq, sq],
            keywords: words("my our local sub if elsif else unless while until for foreach do last next redo return use require package no and or not eq ne lt gt le ge"),
            patterns: [PatternRule("[$@%][A-Za-z_][A-Za-z0-9_]*", .variable), funcCall], commentPrefix: "#"),
        LanguageDefinition(
            name: "Diff", extensions: ["diff", "patch"],
            spans: [SpanRule("+++", "", .heading, lineStart: true), SpanRule("---", "", .heading, lineStart: true), SpanRule("@@", "", .keyword, lineStart: true),
                    SpanRule("+", "", .string, lineStart: true), SpanRule("-", "", .regexp, lineStart: true)]),
        LanguageDefinition(
            name: "Log", extensions: ["log"],
            spans: [],
            patterns: [PatternRule("\\b(?:ERROR|FATAL|CRITICAL|FAIL(?:ED|URE)?)\\b", .regexp), PatternRule("\\b(?:WARN(?:ING)?)\\b", .function),
                       PatternRule("\\b(?:INFO|DEBUG|TRACE|NOTICE)\\b", .keyword),
                       PatternRule("\\d{4}-\\d{2}-\\d{2}[T ]\\d{2}:\\d{2}:\\d{2}(?:[.,]\\d+)?(?:Z|[+-]\\d{2}:?\\d{2})?", .number)]),
    ]
}
