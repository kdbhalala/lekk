//! File-based macOS Keychain items scoped to the bundled executables.
use std::ffi::{c_char, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFType, CFTypeRef, TCFType},
    boolean::CFBoolean,
    data::CFData,
    dictionary::CFDictionary,
    string::{CFString, CFStringRef},
};
use security_framework_sys::{
    base::errSecItemNotFound,
    item::{kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecValueData},
    keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate},
};

// The bindings do not expose the file-based Keychain access-list constructors.
#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTrustedApplicationCreateFromPath(path: *const c_char, application: *mut CFTypeRef) -> i32;
    fn SecAccessCreate(label: CFStringRef, applications: CFArrayRef, access: *mut CFTypeRef) -> i32;
    static kSecAttrAccess: CFStringRef;
    static kSecReturnData: CFStringRef;
}

pub(super) fn bundled(executable: &Path) -> bool {
    executable.parent().is_some_and(|dir| {
        dir.ends_with("Contents/MacOS")
            && dir.ancestors().nth(2).and_then(Path::extension).is_some_and(|ext| ext == "app")
            && dir.join("lekk-ui").is_file()
    })
}

fn checked(status: i32) -> Result<(), String> {
    (status == 0).then_some(()).ok_or_else(|| format!("Keychain error {status}"))
}

fn access(executable: &Path, service: &str) -> Result<CFType, String> {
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
    let applications = CFArray::from_CFTypes(&applications);
    let label = CFString::new(service);
    let mut acl = ptr::null();
    unsafe {
        checked(SecAccessCreate(label.as_concrete_TypeRef(), applications.as_concrete_TypeRef(), &mut acl))?;
        Ok(CFType::wrap_under_create_rule(acl))
    }
}

fn query(account: &str, service: &str) -> Vec<(CFType, CFType)> {
    unsafe {
        vec![
            (CFString::wrap_under_get_rule(kSecClass).into_CFType(), CFString::wrap_under_get_rule(kSecClassGenericPassword).into_CFType()),
            (CFString::wrap_under_get_rule(kSecAttrAccount).into_CFType(), CFString::new(account).into_CFType()),
            (CFString::wrap_under_get_rule(kSecAttrService).into_CFType(), CFString::new(service).into_CFType()),
        ]
    }
}

pub(super) fn delete(account: &str, service: &str) -> Result<(), String> {
    let search = CFDictionary::from_CFType_pairs(&query(account, service));
    let status = unsafe { SecItemDelete(search.as_concrete_TypeRef()) };
    if status == errSecItemNotFound { Ok(()) } else { checked(status) }
}

pub(super) fn set(executable: &Path, account: &str, service: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return delete(account, service);
    }
    let mut attrs = query(account, service);
    let search = CFDictionary::from_CFType_pairs(&attrs);

    let update = unsafe {
        (CFString::wrap_under_get_rule(kSecValueData).into_CFType(), CFData::from_buffer(value.as_bytes()).into_CFType())
    };
    let acl = access(executable, service)?;
    attrs.push(update.clone());
    attrs.push(unsafe { (CFString::wrap_under_get_rule(kSecAttrAccess).into_CFType(), acl) });
    let add = CFDictionary::from_CFType_pairs(&attrs);
    let status = unsafe { SecItemAdd(add.as_concrete_TypeRef(), ptr::null_mut()) };
    if status == security_framework_sys::base::errSecDuplicateItem {
        // Updating the value leaves the existing restricted access list in place.
        let update = CFDictionary::from_CFType_pairs(&[update]);
        return checked(unsafe { SecItemUpdate(search.as_concrete_TypeRef(), update.as_concrete_TypeRef()) });
    }
    checked(status)
}

pub(super) fn find(account: &str, service: &str, read: bool) -> Result<Option<String>, String> {
    let mut attrs = query(account, service);
    if read {
        attrs.push(unsafe {
            (CFString::wrap_under_get_rule(kSecReturnData).into_CFType(), CFBoolean::true_value().into_CFType())
        });
    }
    let query = CFDictionary::from_CFType_pairs(&attrs);
    let mut value = ptr::null();
    let result = if read { &mut value } else { ptr::null_mut() };
    let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), result) };
    if status == errSecItemNotFound {
        return Ok(None);
    }
    checked(status)?;
    if !read {
        return Ok(Some(String::new()));
    }
    let data = unsafe { CFType::wrap_under_create_rule(value) }.downcast::<CFData>()
        .ok_or("Keychain returned an unexpected value")?;
    String::from_utf8(data.bytes().to_vec()).map(Some).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an unlocked macOS Keychain and a signed test binary in a Lekk app bundle"]
    fn signed_bundle_can_read_and_update_its_own_item() {
        let executable = std::env::current_exe().unwrap();
        assert!(bundled(&executable));
        let home = std::env::var("LEKK_HOME").unwrap();
        assert!(Path::new(&home).file_name().unwrap().to_string_lossy().starts_with(".lekkt."));
        let service = "Lekk restricted round16 fixture";
        struct Item<'a>(&'a str, &'a str);
        impl Drop for Item<'_> {
            fn drop(&mut self) {
                delete(self.0, self.1).unwrap();
            }
        }
        let _item = Item(&home, service);
        assert_eq!(find(&home, service, false).unwrap(), None);
        for value in ["fixture", "updated-fixture"] {
            set(&executable, &home, service, value).unwrap();
            assert_eq!(find(&home, service, true).unwrap().as_deref(), Some(value));
        }
        delete(&home, service).unwrap();
        assert_eq!(find(&home, service, false).unwrap(), None);
    }
}
