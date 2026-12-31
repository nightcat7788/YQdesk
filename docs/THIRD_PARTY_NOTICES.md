# Third-party components in the Windows build

The Flutter application includes license notices for the Flutter engine, framework, fonts and Dart packages. Open **设置 → 关于 → 开源许可** to review the notices provided through Flutter’s license registry. The packaged assets also include Flutter’s generated notices.

The Windows client uses native Rust components built from the YQdesk workspace. `RUST_DEPENDENCIES.tsv` lists the resolved third-party packages for the Rust client library, service and command-line tools, including the versions and declared license expressions supplied by their upstream projects. The inventory is a build record. Individual license texts and copyright notices remain applicable to their respective components.

`RUST_LICENSES.txt` collects the top-level license, copyright and notice files included in those packaged crates. Four crates omit the license texts from their package archives. For these, the build includes the MIT and Apache license texts from the matching upstream workspace revisions for [iroh-base and iroh-dns 1.7.0](https://github.com/n0-computer/iroh/tree/21eba9a79aacee3542db5ca2e820c8414e36f26f) and [netwatch and portmapper 0.20.3](https://github.com/n0-computer/net-tools/tree/900a2e64d244f21bbf0dfd610506d511fae5a45a). The inventory and text file do not evaluate transitive native libraries or replace a distribution review.

The Windows build uses the Microsoft Visual C++ x64 runtime. The package includes Microsoft-signed copies of `msvcp140.dll`, `vcruntime140.dll` and `vcruntime140_1.dll` from Visual Studio’s redistributable directory. See Microsoft’s [application-local deployment instructions](https://learn.microsoft.com/en-us/cpp/windows/walkthrough-deploying-a-visual-cpp-application-to-an-application-local-folder?view=msvc-170). Review redistribution terms before shipping and keep these files current with each build.

YQdesk's original code is licensed under Apache-2.0. See LICENSE. Third-party licenses remain in effect.

The standard Windows development build includes OpenGNB Dev 1.7.0 and Wintun 0.14.1 for x64 in the gnb directory. See gnb/NOTICE.txt for provenance and gnb/LICENSE.txt and gnb/WINTUN-LICENSE.txt for the respective licenses. The reduced build omits this directory. The runtime bundle excludes engine sources. Keep it internal pending confirmation of separate distribution rights that cover these specific binaries and their dependencies.
