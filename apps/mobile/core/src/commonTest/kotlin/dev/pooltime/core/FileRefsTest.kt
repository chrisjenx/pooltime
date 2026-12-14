package dev.pooltime.core

import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.transcript.codeSpanPath
import dev.pooltime.core.transcript.fileKind
import dev.pooltime.core.transcript.fileLinks
import dev.pooltime.core.transcript.linkTargetPath
import dev.pooltime.core.transcript.looksLikeText
import dev.pooltime.core.transcript.resolveFilePath
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class FileRefsTest {
    private fun paths(text: String) = fileLinks(text).map { it.second }

    @Test
    fun absoluteHomeAndRelativePathsAreFound() {
        assertEquals(listOf("/Users/me/src/site/public/index.html"), paths("Preview: /Users/me/src/site/public/index.html · PR"))
        assertEquals(listOf("~/src/site/mock.html"), paths("open ~/src/site/mock.html."))
        assertEquals(listOf("docs/design/mock.html"), paths("I wrote docs/design/mock.html for review"))
        assertEquals(listOf("./out/report.html", "../shared/logo.svg"), paths("see ./out/report.html and ../shared/logo.svg"))
        assertEquals(listOf("/tmp/a b.png"), paths("file:///tmp/a%20b.png"))
        // A shell-escaped space stays part of the path.
        assertEquals(listOf("/Users/me/My Designs/board.pen"), paths("""open /Users/me/My\ Designs/board.pen"""))
    }

    @Test
    fun quotedPathsMayHoldSpaces() {
        assertEquals(listOf("/Users/me/My Designs/board.pen"), paths("""cp "/Users/me/My Designs/board.pen" /tmp/"""))
        assertEquals(listOf("~/Design work/hero.psd"), paths("saved to '~/Design work/hero.psd'"))
    }

    @Test
    fun urlsVersionsAndWordsAreNotPaths() {
        assertEquals(emptyList(), paths("https://example.com/a/b.html and http://host/x.png"))
        assertEquals(emptyList(), paths("ratio 1/2.5 and and/or and TCP/IP."))
        assertEquals(emptyList(), paths("user@example.com wrote"))
        assertEquals(emptyList(), paths("see https://github.com/example/site/pull/57"))
    }

    @Test
    fun linksEndBeforeTrailingPunctuation() {
        val t = "Wrote (/tmp/out.html), then src/a.rs."
        val found = fileLinks(t)
        assertEquals(listOf("/tmp/out.html", "src/a.rs"), found.map { it.second })
        assertEquals("/tmp/out.html", t.substring(found[0].first))
    }

    @Test
    fun codeSpansNameWholePaths() {
        assertEquals("src/auth/redirect.ts", codeSpanPath("src/auth/redirect.ts"))
        assertEquals("/tmp/x y.png", codeSpanPath("/tmp/x y.png"))
        assertEquals("index.html", codeSpanPath("index.html"))
        assertEquals("board.pen", codeSpanPath("board.pen"))
        assertNull(codeSpanPath("foo.bar()"))
        assertNull(codeSpanPath("std.io"))
        assertNull(codeSpanPath("next"))
        assertNull(codeSpanPath("a, b"))
    }

    @Test
    fun markdownLinkTargets() {
        assertEquals("docs/mock.html", linkTargetPath("docs/mock.html"))
        assertEquals("mock.html", linkTargetPath("mock.html#top"))
        assertEquals("/tmp/a b.png", linkTargetPath("file:///tmp/a%20b.png"))
        assertEquals("~/x.md", linkTargetPath("~/x.md"))
        assertEquals("My Designs/a.pen", linkTargetPath("<My Designs/a.pen>"))
        assertNull(linkTargetPath("https://example.com/x.png"))
        assertNull(linkTargetPath("mailto:user@example.com"))
        assertNull(linkTargetPath("#section"))
    }

    @Test
    fun referencesResolveAgainstTheSessionFolder() {
        val cwd = "/Users/me/src/site"
        assertEquals("/Users/me/src/site/docs/mock.html", resolveFilePath("docs/mock.html", cwd))
        assertEquals("/Users/me/src/shared/logo.svg", resolveFilePath("../shared/logo.svg", cwd))
        assertEquals("/Users/me/src/site/out/r.html", resolveFilePath("./out/r.html", "$cwd/"))
        assertEquals("/tmp/a.png", resolveFilePath("/tmp/./x/../a.png", cwd))
        assertEquals("~/src/site/mock.html", resolveFilePath("~/src/site/mock.html", cwd))
        assertEquals("~/src/x.md", resolveFilePath("../x.md", "~/src/site"))
        assertNull(resolveFilePath("docs/mock.html", null))
        assertNull(resolveFilePath("docs/mock.html", ""))
    }

    @Test
    fun kindsByExtension() {
        assertEquals(FileKind.Html, fileKind("/a/mock.HTML"))
        assertEquals(FileKind.Svg, fileKind("logo.svg"))
        assertEquals(FileKind.Design, fileKind("/a/board.pen"))
        assertEquals(FileKind.Design, fileKind("/a/hero.psd"))
        assertEquals(FileKind.Binary, fileKind("/a/build.zip"))
        assertEquals(FileKind.Text, fileKind("/a/Makefile"))
        assertEquals(FileKind.Text, fileKind("/a.b/Makefile"))
    }

    @Test
    fun textSniffing() {
        assertTrue(looksLikeText("{\"children\": []}".encodeToByteArray()))
        assertTrue(looksLikeText("héllo ✓".encodeToByteArray()))
        assertFalse(looksLikeText(byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0, 0, 0, 13)))
    }

    @Test
    fun secretsAreNeverAskedFor() {
        for (p in listOf(
            "/Users/me/.ssh/config", "~/.aws/credentials", "/Users/me/.gnupg/pubring.kbx", "/Users/me/Library/Keychains/login.keychain-db",
            "/r/.netrc", "/r/.git-credentials", "/r/.npmrc", "/r/.pypirc", "/r/.env", "/r/.env.local", "/r/tls/server.pem",
            "/r/a.key", "/r/c.p12", "/r/c.pfx", "/r/id_rsa", "/r/id_ed25519.pub", "/r/id_ecdsa", "/r/.git/config", "/r/.kube/config",
            "/r/id_rsa.example", "/r/id_ed25519.example", "/Users/me/library/keychains/x", "/r/.git/modules/sub/config", "/r/.ENV",
        )) assertTrue(dev.pooltime.core.transcript.sensitivePath(p), p)
        // The same list as the agent's (`files::sensitive`).
        for (p in listOf(
            "/r/prod.env", "/r/Staging.ENV", "/r/.envrc", "/r/.dev.vars", "/r/infra/terraform.tfstate", "/r/infra/terraform.tfstate.backup",
            "/r/infra/prod.tfvars", "/r/credentials.json", "/r/Credentials-prod.json", "/r/keys/my-service-account-123.json",
            "/r/app-firebase-adminsdk-abc12.json", "/r/.pgpass", "/r/.bash_history", "/r/zsh_history", "/r/vault.kdbx", "/r/export.1pux",
            "/r/old.agilekeychain/data/default/contents.js", "/r/x.opvault/default/profile.js", "/r/office.ovpn", "/r/putty.ppk",
            "/r/public.asc", "/r/secret.gpg", "/r/AuthKey_ABC.p8", "/r/profile/logins.json", "/r/profile/key4.db",
            "/r/Chrome/Default/Login Data", "/r/Chrome/Default/Cookies", "/r/firefox/cookies.sqlite",
            "/r/bitwarden_export_20261213.json", "/r/Bitwarden-Export.csv", "/r/my_passwords.csv", "/r/lastpass_vault.csv",
            "/r/1Password-export.csv", "/r/keepass-db.csv", "/r/KeePass-export.xml",
        )) assertTrue(dev.pooltime.core.transcript.sensitivePath(p), p)
        for (p in listOf(
            "/r/.env.example", "/r/.env.sample", "/r/.env.template", "/r/src/key.rs", "/r/design/checkout.html", "/r/.github/config.yml",
            "/r/env.md", "/r/credentials.md", "/r/docs/service-account.md", "/r/history.txt", "/r/cookies.md", "/r/app.js",
            "/r/bitwarden.md", "/r/docs/export.csv", "/r/passwords.md", "/r/lastpass.txt", "/r/1password.md", "/r/keepass.md", "/r/sitemap.xml",
        )) {
            assertFalse(dev.pooltime.core.transcript.sensitivePath(p), p)
        }
    }
}
