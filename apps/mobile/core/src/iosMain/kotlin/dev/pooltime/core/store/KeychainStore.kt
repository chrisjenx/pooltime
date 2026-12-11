package dev.pooltime.core.store

import kotlinx.cinterop.BetaInteropApi
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.alloc
import kotlinx.cinterop.convert
import kotlinx.cinterop.memScoped
import kotlinx.cinterop.ptr
import kotlinx.cinterop.value
import platform.CoreFoundation.CFDictionaryAddValue
import platform.CoreFoundation.CFDictionaryCreateMutable
import platform.CoreFoundation.CFMutableDictionaryRef
import platform.CoreFoundation.CFRelease
import platform.CoreFoundation.CFTypeRef
import platform.CoreFoundation.CFTypeRefVar
import platform.CoreFoundation.kCFBooleanTrue
import platform.CoreFoundation.kCFTypeDictionaryKeyCallBacks
import platform.CoreFoundation.kCFTypeDictionaryValueCallBacks
import platform.Foundation.CFBridgingRelease
import platform.Foundation.CFBridgingRetain
import platform.Foundation.NSData
import platform.Foundation.NSString
import platform.Foundation.NSUTF8StringEncoding
import platform.Foundation.NSUserDefaults
import platform.Foundation.create
import platform.Foundation.dataUsingEncoding
import platform.Security.SecItemAdd
import platform.Security.SecItemCopyMatching
import platform.Security.SecItemDelete
import platform.Security.errSecSuccess
import platform.Security.kSecAttrAccessible
import platform.Security.kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
import platform.Security.kSecAttrAccount
import platform.Security.kSecAttrService
import platform.Security.kSecClass
import platform.Security.kSecClassGenericPassword
import platform.Security.kSecMatchLimit
import platform.Security.kSecMatchLimitOne
import platform.Security.kSecReturnData
import platform.Security.kSecValueData

/** Generic-password Keychain items of [service], readable after first unlock, never synced or backed up. */
@OptIn(ExperimentalForeignApi::class, BetaInteropApi::class)
class KeychainStore(private val service: String = "dev.pooltime.app") : SecureStore {

    private fun <T> withQuery(key: String, extra: List<Pair<CFTypeRef?, Any?>>, block: (CFMutableDictionaryRef?) -> T): T {
        val retained = mutableListOf<CFTypeRef?>()
        fun bridge(v: Any?): CFTypeRef? = when (v) {
            is String -> CFBridgingRetain(v as NSString).also { retained += it }
            is NSData -> CFBridgingRetain(v).also { retained += it }
            else -> v as CFTypeRef?
        }
        val dict = CFDictionaryCreateMutable(null, 0.convert(), kCFTypeDictionaryKeyCallBacks.ptr, kCFTypeDictionaryValueCallBacks.ptr)
        val pairs = listOf<Pair<CFTypeRef?, Any?>>(
            kSecClass to kSecClassGenericPassword,
            kSecAttrService to service,
            kSecAttrAccount to key,
        ) + extra
        for ((k, v) in pairs) CFDictionaryAddValue(dict, k, bridge(v))
        try {
            return block(dict)
        } finally {
            CFRelease(dict)
            retained.forEach { CFRelease(it) }
        }
    }

    override fun read(key: String): String? = memScoped {
        val result = alloc<CFTypeRefVar>()
        val status = withQuery(key, listOf(kSecReturnData to kCFBooleanTrue, kSecMatchLimit to kSecMatchLimitOne)) {
            SecItemCopyMatching(it, result.ptr)
        }
        if (status != errSecSuccess) return null
        val data = CFBridgingRelease(result.value) as? NSData ?: return null
        NSString.create(data = data, encoding = NSUTF8StringEncoding)?.toString()
    }

    override fun write(key: String, value: String) {
        delete(key)
        val data = (value as NSString).dataUsingEncoding(NSUTF8StringEncoding) ?: return
        withQuery(key, listOf(kSecValueData to data, kSecAttrAccessible to kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly)) {
            SecItemAdd(it, null)
        }
    }

    override fun delete(key: String) {
        withQuery(key, emptyList()) { SecItemDelete(it) }
    }

    /**
     * Keychain items outlive the app: after an uninstall and reinstall the old fleet token would
     * still be there. UserDefaults do not survive an uninstall, so a missing marker means this is
     * a fresh install and every item of [service] is stale.
     */
    fun wipeIfFreshInstall(defaults: NSUserDefaults = NSUserDefaults.standardUserDefaults) {
        if (defaults.boolForKey(INSTALLED_MARKER)) return
        val dict = CFDictionaryCreateMutable(null, 0.convert(), kCFTypeDictionaryKeyCallBacks.ptr, kCFTypeDictionaryValueCallBacks.ptr)
        val serviceRef = CFBridgingRetain(service as NSString)
        try {
            CFDictionaryAddValue(dict, kSecClass, kSecClassGenericPassword)
            CFDictionaryAddValue(dict, kSecAttrService, serviceRef)
            SecItemDelete(dict)
        } finally {
            CFRelease(dict)
            CFRelease(serviceRef)
        }
        defaults.setBool(true, forKey = INSTALLED_MARKER)
    }

    companion object {
        const val INSTALLED_MARKER = "pooltime.keychain.installed"
    }
}
