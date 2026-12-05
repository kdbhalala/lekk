//! File-based macOS Keychain items scoped to the bundled executables.
use std::ffi::{c_char, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFType, CFTypeRef, TCFType},
    boolean::CFBoolean,
    data::{CFData, CFDataRef},
    dictionary::CFDictionary,
    string::{CFString, CFStringRef},
};
use security_framework_sys::{
    base::errSecItemNotFound,
    item::{
        kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecReturnRef,
        kSecValueData,
    },
    keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete, SecKeychainItemFreeContent},
};

// The bindings do not expose the file-based Keychain access-list constructors.
#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTrustedApplicationCreateFromPath(path: *const c_char, application: *mut CFTypeRef)
        -> i32;
    fn SecAccessCreate(label: CFStringRef, applications: CFArrayRef, access: *mut CFTypeRef)
        -> i32;
    static kSecAttrAccess: CFStringRef;
    fn SecKeychainItemCopyAccess(item: CFTypeRef, access: *mut CFTypeRef) -> i32;
    fn SecAccessCopyACLList(access: CFTypeRef, entries: *mut CFArrayRef) -> i32;
    fn SecACLCopyAuthorizations(entry: CFTypeRef) -> CFArrayRef;
    fn SecACLCopyContents(
        entry: CFTypeRef,
        apps: *mut CFArrayRef,
        label: *mut CFStringRef,
        prompt: *mut u16,
    ) -> i32;
    fn SecTrustedApplicationCopyData(app: CFTypeRef, data: *mut CFDataRef) -> i32;
    fn SecKeychainItemCopyContent(
        item: CFTypeRef,
        class: *mut u32,
        attrs: *mut c_void,
        length: *mut u32,
        data: *mut *mut c_void,
    ) -> i32;
    static kSecACLAuthorizationAny: CFStringRef;
    static kSecACLAuthorizationDecrypt: CFStringRef;
}

pub(super) fn bundled(executable: &Path) -> bool {
    executable.parent().is_some_and(|dir| {
        dir.ends_with("Contents/MacOS")
            && dir
                .ancestors()
                .nth(2)
                .and_then(Path::extension)
                .is_some_and(|ext| ext == "app")
            && dir.join("lekk-ui").is_file()
    })
}

fn checked(status: i32) -> Result<(), String> {
    (status == 0)
        .then_some(())
        .ok_or_else(|| format!("Keychain error {status}"))
}

fn trusted_apps(executable: &Path) -> Result<Vec<CFType>, String> {
    let mut applications = Vec::new();
    for path in [executable.to_owned(), executable.with_file_name("lekk-ui")] {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let mut app = ptr::null();
        // Security returns a retained object on success.
        unsafe {
            checked(SecTrustedApplicationCreateFromPath(path.as_ptr(), &mut app))?;
            applications.push(CFType::wrap_under_create_rule(app));
        }
    }
    Ok(applications)
}

fn access(applications: Option<&CFArray<CFType>>, service: &str) -> Result<CFType, String> {
    let applications = applications.map_or(ptr::null(), TCFType::as_concrete_TypeRef);
    let label = CFString::new(service);
    let mut acl = ptr::null();
    unsafe {
        checked(SecAccessCreate(
            label.as_concrete_TypeRef(),
            applications,
            &mut acl,
        ))?;
        Ok(CFType::wrap_under_create_rule(acl))
    }
}

fn query(account: &str, service: &str) -> Vec<(CFType, CFType)> {
    unsafe {
        vec![
            (
                CFString::wrap_under_get_rule(kSecClass).into_CFType(),
                CFString::wrap_under_get_rule(kSecClassGenericPassword).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccount).into_CFType(),
                CFString::new(account).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrService).into_CFType(),
                CFString::new(service).into_CFType(),
            ),
        ]
    }
}

type Attributes = Vec<(CFType, CFType)>;

fn delete(attrs: &Attributes) -> Result<(), String> {
    let search = CFDictionary::from_CFType_pairs(attrs);
    let status = unsafe { SecItemDelete(search.as_concrete_TypeRef()) };
    if status == errSecItemNotFound {
        Ok(())
    } else {
        checked(status)
    }
}

pub(super) fn set(
    executable: &Path,
    account: &str,
    service: &str,
    value: &str,
) -> Result<(), String> {
    let attrs = query(account, service);
    store(executable, service, value, attrs.clone(), &attrs)
}

fn store(
    executable: &Path,
    service: &str,
    value: &str,
    attrs: Attributes,
    search: &Attributes,
) -> Result<(), String> {
    if value.is_empty() {
        return delete(search);
    }
    let apps = CFArray::from_CFTypes(&trusted_apps(executable)?);
    let acl = access(Some(&apps), service)?;
    let status = add(attrs.clone(), acl.clone(), value);
    if status == security_framework_sys::base::errSecDuplicateItem {
        delete(search)?;
        return checked(add(attrs, acl, value));
    }
    checked(status)
}

fn add(mut attrs: Attributes, acl: CFType, value: &str) -> i32 {
    unsafe {
        attrs.push((
            CFString::wrap_under_get_rule(kSecValueData).into_CFType(),
            CFData::from_buffer(value.as_bytes()).into_CFType(),
        ));
        attrs.push((
            CFString::wrap_under_get_rule(kSecAttrAccess).into_CFType(),
            acl,
        ));
        let add = CFDictionary::from_CFType_pairs(&attrs);
        SecItemAdd(add.as_concrete_TypeRef(), ptr::null_mut())
    }
}

fn item(mut attrs: Attributes) -> Result<Option<CFType>, String> {
    attrs.push(unsafe {
        (
            CFString::wrap_under_get_rule(kSecReturnRef).into_CFType(),
            CFBoolean::true_value().into_CFType(),
        )
    });
    let query = CFDictionary::from_CFType_pairs(&attrs);
    let mut value = ptr::null();
    let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut value) };
    if status == errSecItemNotFound {
        return Ok(None);
    }
    checked(status)?;
    Ok(Some(unsafe { CFType::wrap_under_create_rule(value) }))
}

pub(super) fn find(
    executable: &Path,
    account: &str,
    service: &str,
    read: bool,
) -> Result<Option<String>, String> {
    find_item(executable, query(account, service), read)
}

fn find_item(executable: &Path, search: Attributes, read: bool) -> Result<Option<String>, String> {
    let Some(item) = item(search)? else {
        return Ok(None);
    };
    if !has_restricted_access(&item, executable)? {
        return Ok(None);
    }
    if !read {
        return Ok(Some(String::new()));
    }
    // Read through the verified item reference. A fresh lookup could select a replacement.
    let mut size = 0;
    let mut data = ptr::null_mut();
    unsafe {
        checked(SecKeychainItemCopyContent(
            item.as_CFTypeRef(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
            &mut data,
        ))?;
        if data.is_null() {
            return Ok(Some(String::new()));
        }
        let result = String::from_utf8(
            std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec(),
        );
        SecKeychainItemFreeContent(ptr::null_mut(), data);
        result.map(Some).map_err(|e| e.to_string())
    }
}

fn application_ids(apps: impl IntoIterator<Item = CFType>) -> Result<Vec<Vec<u8>>, String> {
    // Compare the full Security application identities, not labels or paths.
    let mut ids = Vec::new();
    for app in apps {
        let mut data = ptr::null();
        unsafe {
            checked(SecTrustedApplicationCopyData(app.as_CFTypeRef(), &mut data))?;
            ids.push(CFData::wrap_under_create_rule(data).bytes().to_vec());
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

fn has_restricted_access(item: &CFType, executable: &Path) -> Result<bool, String> {
    let expected = application_ids(trusted_apps(executable)?)?;
    unsafe {
        let mut acl = ptr::null();
        checked(SecKeychainItemCopyAccess(item.as_CFTypeRef(), &mut acl))?;
        let acl = CFType::wrap_under_create_rule(acl);
        let mut entries = ptr::null();
        checked(SecAccessCopyACLList(acl.as_CFTypeRef(), &mut entries))?;
        let entries = CFArray::<CFType>::wrap_under_create_rule(entries);
        let any = CFString::wrap_under_get_rule(kSecACLAuthorizationAny);
        let decrypt = CFString::wrap_under_get_rule(kSecACLAuthorizationDecrypt);
        // Check every rule that could authorize reading, including wildcard rules.
        let mut found = false;
        for entry in &entries {
            let auths = SecACLCopyAuthorizations(entry.as_CFTypeRef());
            if auths.is_null() {
                return Ok(false);
            }
            let auths = CFArray::<CFString>::wrap_under_create_rule(auths);
            if auths.iter().any(|tag| *tag == any) {
                return Ok(false);
            }
            if !auths.iter().any(|tag| *tag == decrypt) {
                continue;
            }
            let mut apps = ptr::null();
            let mut label = ptr::null();
            let mut prompt = 0;
            checked(SecACLCopyContents(
                entry.as_CFTypeRef(),
                &mut apps,
                &mut label,
                &mut prompt,
            ))?;
            let _label = (!label.is_null()).then(|| CFString::wrap_under_create_rule(label));
            if apps.is_null() {
                return Ok(false);
            }
            let apps = CFArray::<CFType>::wrap_under_create_rule(apps);
            if application_ids(apps.iter().map(|app| (*app).clone()))? != expected {
                return Ok(false);
            }
            found = true;
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use security_framework_sys::{
        item::{kSecMatchSearchList, kSecUseKeychain},
        keychain::SecKeychainCreate,
    };

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainDelete(keychain: CFTypeRef) -> i32;
    }

    struct TestKeychain(CFType);

    impl Drop for TestKeychain {
        fn drop(&mut self) {
            // TempDir also removes the file if Security cannot delete it.
            unsafe { SecKeychainDelete(self.0.as_CFTypeRef()) };
        }
    }

    #[test]
    fn replaces_an_open_item_and_refuses_to_read_it_before_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path =
            CString::new(dir.path().join("fixture.keychain").as_os_str().as_bytes()).unwrap();
        let password = b"fixture";
        let keychain = unsafe {
            let mut keychain = ptr::null_mut();
            checked(SecKeychainCreate(
                path.as_ptr(),
                password.len() as u32,
                password.as_ptr().cast(),
                0,
                ptr::null_mut(),
                &mut keychain,
            ))
            .unwrap();
            TestKeychain(CFType::wrap_under_create_rule(keychain.cast()))
        };
        let mut search = query("fixture", "fixture");
        let mut attrs = search.clone();
        unsafe {
            let list = CFArray::from_CFTypes(std::slice::from_ref(&keychain.0));
            search.push((
                CFString::wrap_under_get_rule(kSecMatchSearchList).into_CFType(),
                list.into_CFType(),
            ));
            attrs.push((
                CFString::wrap_under_get_rule(kSecUseKeychain).into_CFType(),
                keychain.0.clone(),
            ));
        }
        let executable = std::env::current_exe().unwrap();
        let bundle = dir.path().join("Fixture.app/Contents/MacOS");
        std::fs::create_dir_all(&bundle).unwrap();
        let ui = bundle.join("lekk-ui");
        std::fs::copy("/usr/bin/true", &ui).unwrap();
        let daemon = bundle.join(executable.file_name().unwrap());
        std::fs::copy(&executable, &daemon).unwrap();

        checked(add(
            attrs.clone(),
            access(None, "fixture").unwrap(),
            "open fixture",
        ))
        .unwrap();
        let old = item(search.clone()).unwrap().unwrap();
        assert!(!has_restricted_access(&old, &daemon).unwrap());
        assert_eq!(find_item(&daemon, search.clone(), true).unwrap(), None);

        store(&daemon, "fixture", "restricted fixture", attrs, &search).unwrap();
        assert_eq!(
            find_item(&daemon, search.clone(), true).unwrap().as_deref(),
            Some("restricted fixture")
        );
        assert!(has_restricted_access(&item(search.clone()).unwrap().unwrap(), &daemon).unwrap());
        // A retained reference to the deleted item no longer returns its former value.
        let mut data = ptr::null_mut();
        let mut size = 0;
        let status = unsafe {
            SecKeychainItemCopyContent(
                old.as_CFTypeRef(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut size,
                &mut data,
            )
        };
        if !data.is_null() {
            unsafe { SecKeychainItemFreeContent(ptr::null_mut(), data) };
        }
        assert_ne!(status, 0);
        delete(&search).unwrap();
    }
}
