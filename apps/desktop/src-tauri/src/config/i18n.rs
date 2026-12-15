
    #[test]
    fn arabic_labels_are_translated() {
        assert_eq!(pick("menu.file", Lang::Ar), "ملف");
        assert_eq!(pick("menu.help", Lang::Ar), "مساعدة");
    }
}
