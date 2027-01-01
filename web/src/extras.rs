fn ptr_seg(k: &str) -> String {
    k.replace('~', "~0").replace('/', "~1")
}