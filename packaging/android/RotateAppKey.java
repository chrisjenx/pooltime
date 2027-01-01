import com.android.apksig.SigningCertificateLineage;
import com.android.apksig.SigningCertificateLineage.SignerCapabilities;
import com.android.apksig.SigningCertificateLineage.SignerConfig;
import java.io.File;
import java.io.FileInputStream;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;

/**
 * What `apksigner rotate` does, without the new key's private half (rotate-app-key.sh): the old key
 * signs the new certificate, nothing more, so the new key never has to be on the old one's machine.
 */
class RotateAppKey {
    @SuppressWarnings("deprecation") // the newer builders are missing in older build tools
    public static void main(String[] a) throws Exception {
        char[] pass = System.getenv("OLD_PASS").toCharArray();
        String alias = System.getenv("OLD_ALIAS");
        KeyStore ks = KeyStore.getInstance(new File(a[0]), pass);
        SignerConfig old = new SignerConfig.Builder(
            (PrivateKey) ks.getKey(alias, pass), (X509Certificate) ks.getCertificate(alias)).build();
        X509Certificate cert;
        try (FileInputStream in = new FileInputStream(a[1])) {
            cert = (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(in);
        }
        // The API wants a private key for the new signer too, and doesn't use it here.
        PrivateKey unused = KeyPairGenerator.getInstance("EC").generateKeyPair().getPrivate();
        SignerConfig next = new SignerConfig.Builder(unused, cert).build();
        // The app declares a permission of its own (androidx's), which Android otherwise calls a duplicate.
        SignerCapabilities updateOnly = new SignerCapabilities.Builder()
            .setInstalledData(true).setPermission(true)
            .setSharedUid(false).setRollback(false).setAuth(false)
            .build();
        SigningCertificateLineage lineage = new SigningCertificateLineage.Builder(old, next)
            .setMinSdkVersion(28).setOriginalCapabilities(updateOnly).build();
        lineage.writeToFile(new File(a[2]));
        System.out.println("wrote " + a[2]);
    }
}
